// SPDX-License-Identifier: GPL-3.0-or-later
use bkpt_protocol::code::{BASELINE, GraphEdge, GraphFocus, GraphNode};
use gpui::{prelude::*, *};
use gpui_component::{
    IconName, Selectable, Sizable,
    button::{Button, ButtonVariants},
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    f32::consts::{PI, TAU},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use util::ResultExt as _;
use va_gpui_kit::theme::{Palette, current_palette, sp};

const EXTENT: (f32, f32) = (1080., 790.);
const TRANSITION_SECONDS: f32 = 0.8;
const MOTION_INTERVAL: Duration = Duration::from_millis(42);
const NODE_BUDGET: usize = 4_096;
const MAP_NODE_LIMITS: [usize; 3] = [128, 256, 512];
const DEFAULT_MAP_DETAIL: usize = 1;
const EDGE_BUDGET: usize = 3_000;
const LABEL_BUDGET: usize = 180;
const CARD_SIZE: (f32, f32) = (218., 72.);
const CARD_STEP: (f32, f32) = (294., 108.);

#[derive(Default)]
pub(super) struct Scene {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    indices: HashMap<String, usize>,
}
impl Scene {
    pub fn build(nodes: Vec<GraphNode>, edges: Vec<GraphEdge>, _: Option<&Self>) -> Self {
        let indices = nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (node.symbol.id.clone(), index))
            .collect();
        Self {
            nodes,
            edges,
            indices,
        }
    }
}

pub(super) struct Presentation {
    pub scene: Arc<Scene>,
    pub focus: GraphFocus,
    roles: Vec<u8>,
    edges: Vec<u8>,
    maps: [MapLayout; 3],
    labels: Vec<(String, usize)>,
    linear: LinearLayout,
}
impl Presentation {
    pub fn new(scene: Arc<Scene>, focus: GraphFocus) -> Self {
        let mut roles = vec![0; scene.nodes.len()];
        let mut depths = vec![0; scene.nodes.len()];
        for &[node, depth] in &focus.downstream {
            if let Some(role) = roles.get_mut(node as usize) {
                *role = 4;
                depths[node as usize] = depth;
            }
        }
        for &[node, depth] in &focus.upstream {
            if let Some(role) = roles.get_mut(node as usize) {
                *role = if depth <= 1 { 2 } else { 3 };
                depths[node as usize] = depth;
            }
        }
        for &node in &focus.seeds {
            if let Some(role) = roles.get_mut(node as usize) {
                *role = 1;
                depths[node as usize] = 0;
            }
        }
        let mut edges = vec![0; scene.edges.len()];
        for &[edge, mask] in &focus.edges {
            if let Some(value) = edges.get_mut(edge as usize) {
                *value = mask as u8;
            }
        }
        let labels = scene
            .nodes
            .iter()
            .map(|node| {
                let mut label = node.symbol.name.chars().take(36).collect::<String>();
                if node.symbol.name.chars().count() > 36 {
                    label.push('…');
                }
                if has_boundary(node) {
                    label.push_str(" ?");
                }
                let length = label.chars().count();
                (label, length)
            })
            .collect();
        let linear = LinearLayout::new(&scene, &roles, &depths, &edges, !focus.seeds.is_empty());
        let maps =
            MAP_NODE_LIMITS.map(|limit| MapLayout::new(&scene, &roles, &depths, &edges, limit));
        Self {
            scene,
            focus,
            roles,
            edges,
            maps,
            labels,
            linear,
        }
    }
}

struct MapLayout {
    nodes: Vec<usize>,
    slots: HashMap<usize, usize>,
    positions: Vec<(f32, f32)>,
    edges: Vec<usize>,
}
impl MapLayout {
    fn new(scene: &Scene, roles: &[u8], depths: &[u32], edges: &[u8], limit: usize) -> Self {
        let mut adjacency = vec![Vec::new(); scene.nodes.len()];
        for (index, edge) in scene.edges.iter().enumerate() {
            let (caller, callee) = (edge.caller as usize, edge.callee as usize);
            if edges[index] != 0 && roles[caller] != 0 && roles[callee] != 0 {
                adjacency[caller].push((callee, index));
                adjacency[callee].push((caller, index));
            }
        }
        for neighbors in &mut adjacency {
            neighbors.sort_unstable_by_key(|&(index, edge)| {
                (depths[index], &scene.nodes[index].symbol.id, edges[edge])
            });
        }
        let mut seeds: Vec<_> = roles
            .iter()
            .enumerate()
            .filter_map(|(index, &role)| (role == 1).then_some(index))
            .collect();
        seeds.sort_unstable_by_key(|&index| &scene.nodes[index].symbol.id);
        seeds.truncate(limit);
        let mut nodes = seeds;
        let mut slots: HashMap<_, _> = nodes
            .iter()
            .enumerate()
            .map(|(slot, &index)| (index, slot))
            .collect();
        let mut queue: VecDeque<_> = nodes.iter().copied().collect();
        let mut tree_edges = Vec::new();
        while let Some(index) = queue.pop_front() {
            for &(neighbor, edge) in &adjacency[index] {
                if nodes.len() == limit {
                    break;
                }
                if let std::collections::hash_map::Entry::Vacant(entry) = slots.entry(neighbor) {
                    entry.insert(nodes.len());
                    nodes.push(neighbor);
                    queue.push_back(neighbor);
                    tree_edges.push(edge);
                }
            }
            if nodes.len() == limit {
                break;
            }
        }
        // Keep a proven route to every displayed node before filling the edge budget.
        let mut selected_edges: HashSet<_> = tree_edges.iter().copied().collect();
        let mut extra_edges: Vec<_> = scene
            .edges
            .iter()
            .enumerate()
            .filter_map(|(index, edge)| {
                (edges[index] != 0
                    && slots.contains_key(&(edge.caller as usize))
                    && slots.contains_key(&(edge.callee as usize))
                    && !selected_edges.contains(&index))
                .then_some(index)
            })
            .collect();
        extra_edges.sort_unstable_by_key(|&index| {
            let edge = &scene.edges[index];
            (
                slots[&(edge.caller as usize)].max(slots[&(edge.callee as usize)]),
                &scene.nodes[edge.caller as usize].symbol.id,
                &scene.nodes[edge.callee as usize].symbol.id,
            )
        });
        for edge in extra_edges
            .into_iter()
            .take((limit * 3).saturating_sub(tree_edges.len()))
        {
            if selected_edges.insert(edge) {
                tree_edges.push(edge);
            }
        }
        let mut groups = [Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for &index in &nodes {
            groups[roles[index] as usize].push(index);
        }
        let mut positions = vec![(0., 0.); nodes.len()];
        for (role, group) in groups.iter_mut().enumerate() {
            group.sort_unstable_by_key(|&index| &scene.nodes[index].symbol.id);
            let count = group.len();
            for (slot, &index) in group.iter().enumerate() {
                // Spread dense groups over nearby arcs instead of stacking points on one ring.
                let rings = count.div_ceil(28).clamp(1, 6);
                let ring = slot % rings;
                let ring_count = (count - ring).div_ceil(rings);
                let fraction = ((slot / rings) as f32 + 0.5) / ring_count.max(1) as f32;
                let offset = ring as f32 * 19.;
                let (radius, angle) = match role {
                    1 if count == 1 => (0., 0.),
                    1 => (65. + offset, fraction * TAU - PI / 2.),
                    2 => (205. + offset, PI * (0.62 + fraction * 0.76)),
                    3 => (250. + offset, PI * (0.55 + fraction * 0.9)),
                    _ => (210. + offset, PI * (-0.4 + fraction * 0.8)),
                };
                positions[slots[&index]] = (radius * angle.cos(), radius * angle.sin() * 0.73);
            }
        }
        Self {
            nodes,
            slots,
            positions,
            edges: tree_edges,
        }
    }
}

struct LinearNode {
    index: usize,
    position: (f32, f32),
    title: String,
    location: String,
    status: &'static str,
}
struct LinearLayout {
    nodes: Vec<LinearNode>,
    slots: Vec<Option<usize>>,
    edges: Vec<usize>,
    center: (f32, f32),
    extent: (f32, f32),
}
impl LinearLayout {
    fn new(scene: &Scene, roles: &[u8], depths: &[u32], edges: &[u8], focused: bool) -> Self {
        let mut columns = BTreeMap::<i64, Vec<usize>>::new();
        if focused {
            for (index, &role) in roles.iter().enumerate() {
                let column = match role {
                    1 => 0,
                    2 | 3 => -i64::from(depths[index].max(1)),
                    4 => i64::from(depths[index].max(1)),
                    _ => continue,
                };
                columns.entry(column).or_default().push(index);
            }
        }
        let left = *columns.keys().next().unwrap_or(&0) as f32 * CARD_STEP.0;
        let right = *columns.keys().next_back().unwrap_or(&0) as f32 * CARD_STEP.0;
        let rows = columns.values().map(Vec::len).max().unwrap_or(1);
        let mut nodes = Vec::new();
        let mut slots = vec![None; scene.nodes.len()];
        for (column, mut group) in columns {
            group.sort_unstable_by(|&left, &right| {
                scene.nodes[left]
                    .symbol
                    .id
                    .cmp(&scene.nodes[right].symbol.id)
            });
            let middle = group.len().saturating_sub(1) as f32 / 2.;
            for (row, index) in group.into_iter().enumerate() {
                let node = &scene.nodes[index];
                slots[index] = Some(nodes.len());
                nodes.push(LinearNode {
                    index,
                    position: (
                        column as f32 * CARD_STEP.0,
                        (row as f32 - middle) * CARD_STEP.1,
                    ),
                    title: node
                        .symbol
                        .name
                        .rsplit("::")
                        .next()
                        .unwrap_or(&node.symbol.name)
                        .to_owned(),
                    location: format!(
                        "{} · {}",
                        node.symbol.kind.label(),
                        compact_location(&node.symbol.path, node.symbol.start_line)
                    ),
                    status: if node.snapshots == BASELINE {
                        if has_boundary(node) {
                            "Removed · ⚠ Incomplete"
                        } else {
                            "Removed since baseline"
                        }
                    } else if has_boundary(node) {
                        if node.symbol.changed {
                            "Edited · ⚠ Incomplete"
                        } else {
                            "⚠ Incomplete"
                        }
                    } else if node.symbol.changed {
                        "Edited"
                    } else {
                        ""
                    },
                });
            }
        }
        let edges = scene
            .edges
            .iter()
            .enumerate()
            .filter_map(|(index, edge)| {
                (edges[index] != 0
                    && slots[edge.caller as usize].is_some()
                    && slots[edge.callee as usize].is_some())
                .then_some(index)
            })
            .collect();
        Self {
            nodes,
            slots,
            edges,
            center: ((left + right) / 2., 0.),
            extent: (
                right - left + CARD_SIZE.0,
                rows.saturating_sub(1) as f32 * CARD_STEP.1 + CARD_SIZE.1,
            ),
        }
    }
}

fn compact_location(path: &str, line: u32) -> String {
    let location = format!("{path}:{line}");
    let length = location.chars().count();
    if length <= 32 {
        location
    } else {
        format!(
            "…{}",
            location.chars().skip(length - 31).collect::<String>()
        )
    }
}

#[derive(Clone, Copy)]
struct Vertex {
    position: (f32, f32),
    opacity: f32,
}
struct Frame {
    presentation: Arc<Presentation>,
    vertices: Vec<Vertex>,
    detail: usize,
}
impl Frame {
    fn settled(presentation: Arc<Presentation>, angle: f32, detail: usize) -> Self {
        let rotation = angle.sin_cos();
        let vertices = presentation.maps[detail]
            .positions
            .iter()
            .map(|&position| Vertex {
                position: orbit(position, rotation),
                opacity: 1.,
            })
            .collect();
        Self {
            presentation,
            vertices,
            detail,
        }
    }
    fn interpolate(
        presentation: Arc<Presentation>,
        from: &Self,
        progress: f32,
        angle: f32,
        detail: usize,
    ) -> Self {
        let mut target = Self::settled(presentation, angle, detail);
        if progress >= 1. {
            return target;
        }
        let progress = progress.clamp(0., 1.);
        let eased = progress * progress * (3. - 2. * progress);
        for (index, vertex) in target.vertices.iter_mut().enumerate() {
            let index = target.presentation.maps[detail].nodes[index];
            let id = &target.presentation.scene.nodes[index].symbol.id;
            if let Some(old) = from
                .presentation
                .scene
                .indices
                .get(id)
                .and_then(|old| from.presentation.maps[from.detail].slots.get(old))
                .and_then(|&slot| from.vertices.get(slot))
            {
                vertex.position = interpolate_position(old.position, vertex.position, eased);
                vertex.opacity = old.opacity + (vertex.opacity - old.opacity) * eased;
            } else {
                vertex.opacity *= eased;
            }
        }
        target
    }
}
fn orbit(position: (f32, f32), (sin, cos): (f32, f32)) -> (f32, f32) {
    (
        position.0 * cos - position.1 / 0.73 * sin,
        (position.0 * sin + position.1 / 0.73 * cos) * 0.73,
    )
}
fn interpolate_position(from: (f32, f32), to: (f32, f32), progress: f32) -> (f32, f32) {
    if progress <= 0. {
        return from;
    }
    if progress >= 1. {
        return to;
    }
    let bend = (PI * progress).sin() * 0.12;
    let delta = (to.0 - from.0, to.1 - from.1);
    (
        from.0 + delta.0 * progress - delta.1 * bend,
        from.1 + delta.1 * progress + delta.0 * bend,
    )
}

#[derive(Clone)]
pub(super) struct Selected {
    pub node: usize,
    pub open: bool,
}
impl EventEmitter<Selected> for GraphView {}
struct HitMap {
    scene: Arc<Scene>,
    targets: Vec<(usize, Bounds<Pixels>)>,
}

pub(super) struct GraphView {
    pub presentation: Arc<Presentation>,
    frame: Arc<Frame>,
    from: Arc<Frame>,
    transition: Instant,
    generation: u64,
    settled: bool,
    published_frames: u64,
    motion: bool,
    rotating: bool,
    angle: f32,
    animation: Option<Task<()>>,
    linear: bool,
    map_detail: usize,
    other_camera: (f32, Point<Pixels>),
    linear_fit_all: bool,
    zoom: f32,
    pan: Point<Pixels>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    last_paint: Rc<Cell<Instant>>,
    hits: Rc<RefCell<HitMap>>,
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
    hovered: Option<usize>,
    last_clicked: Option<String>,
    interaction: Instant,
}
impl GraphView {
    pub fn new() -> Self {
        let scene = Arc::new(Scene::default());
        let presentation = Arc::new(Presentation::new(scene.clone(), GraphFocus::default()));
        let frame = Arc::new(Frame::settled(presentation.clone(), 0., DEFAULT_MAP_DETAIL));
        Self {
            presentation,
            from: frame.clone(),
            frame,
            transition: Instant::now(),
            generation: 0,
            settled: true,
            published_frames: 0,
            motion: true,
            rotating: false,
            angle: 0.,
            animation: None,
            linear: false,
            map_detail: DEFAULT_MAP_DETAIL,
            other_camera: (1., point(px(0.), px(0.))),
            linear_fit_all: false,
            zoom: 1.,
            pan: point(px(0.), px(0.)),
            bounds: Rc::new(Cell::new(Bounds::default())),
            last_paint: Rc::new(Cell::new(Instant::now())),
            hits: Rc::new(RefCell::new(HitMap {
                scene,
                targets: Vec::new(),
            })),
            drag: None,
            hovered: None,
            last_clicked: None,
            interaction: Instant::now(),
        }
    }
    pub fn set(&mut self, presentation: Arc<Presentation>, reset: bool, cx: &mut Context<Self>) {
        if Arc::ptr_eq(&self.presentation.scene, &presentation.scene)
            && self.presentation.roles == presentation.roles
            && self.presentation.edges == presentation.edges
            && self.presentation.focus.upstream == presentation.focus.upstream
            && self.presentation.focus.downstream == presentation.focus.downstream
        {
            return;
        }
        let focus_changed = !self
            .presentation
            .focus
            .seeds
            .iter()
            .filter_map(|&index| self.presentation.scene.nodes.get(index as usize))
            .map(|node| &node.symbol.id)
            .eq(presentation
                .focus
                .seeds
                .iter()
                .filter_map(|&index| presentation.scene.nodes.get(index as usize))
                .map(|node| &node.symbol.id));
        if focus_changed {
            if self.linear {
                self.zoom = 1.;
                self.pan = point(px(0.), px(0.));
            } else {
                self.other_camera = (1., point(px(0.), px(0.)));
            }
            self.linear_fit_all = false;
        }
        self.from = self.frame.clone();
        self.presentation = presentation;
        self.transition = Instant::now();
        self.settled = false;
        self.generation += 1;
        self.hovered = None;
        if reset {
            self.fit();
        }
        self.start_motion(cx);
        cx.notify();
    }
    fn start_motion(&mut self, cx: &mut Context<Self>) {
        if self.presentation.maps[self.map_detail].nodes.is_empty() {
            self.animation = None;
            self.frame = Arc::new(Frame::settled(
                self.presentation.clone(),
                self.angle,
                self.map_detail,
            ));
            self.from = self.frame.clone();
            self.settled = true;
            return;
        }
        if self.linear || self.animation.is_some() {
            return;
        }
        let this = cx.weak_entity();
        let mut async_cx = cx.to_async();
        let background = cx.background_executor().clone();
        // Paint never requests another frame. Use idle publication where supported,
        // paced publication elsewhere, and one low-priority worker without a backlog.
        self.animation =
            Some(
                cx.foreground_executor().spawn_when_idle(None, async move {
                    loop {
                        background.timer(MOTION_INTERVAL).await;
                        let job = this.update(&mut async_cx, |this, _| {
                            if this.last_paint.get().elapsed() > Duration::from_millis(300)
                                || this.drag.is_some()
                            {
                                this.animation = None;
                                return None;
                            }
                            let progress = if this.motion {
                                (this.transition.elapsed().as_secs_f32() / TRANSITION_SECONDS)
                                    .min(1.)
                            } else {
                                1.
                            };
                            let rotate = this.rotating
                                && this.motion
                                && this.hovered.is_none()
                                && this.interaction.elapsed() > Duration::from_millis(250);
                            if rotate {
                                this.angle += MOTION_INTERVAL.as_secs_f32() * 0.035;
                            }
                            Some((
                                this.generation,
                                this.presentation.clone(),
                                this.from.clone(),
                                progress,
                                this.angle,
                                this.map_detail,
                                rotate,
                            ))
                        });
                        let Ok(Some((
                            generation,
                            presentation,
                            from,
                            progress,
                            angle,
                            detail,
                            rotate,
                        ))) = job
                        else {
                            break;
                        };
                        let frame = background
                            .spawn_with_priority(Priority::Low, async move {
                                Arc::new(Frame::interpolate(
                                    presentation,
                                    &from,
                                    progress,
                                    angle,
                                    detail,
                                ))
                            })
                            .await;
                        let keep_running = this.update(&mut async_cx, |this, cx| {
                            if this.generation != generation {
                                return true;
                            }
                            this.frame = frame;
                            this.published_frames += 1;
                            this.settled = progress >= 1.;
                            cx.notify();
                            if progress < 1. || rotate {
                                true
                            } else {
                                this.animation = None;
                                false
                            }
                        });
                        if !matches!(keep_running, Ok(true)) {
                            break;
                        }
                    }
                }),
            );
    }
    pub(super) fn set_linear(&mut self, linear: bool, cx: &mut Context<Self>) {
        if self.linear == linear {
            return;
        }
        self.linear = linear;
        std::mem::swap(&mut self.zoom, &mut self.other_camera.0);
        std::mem::swap(&mut self.pan, &mut self.other_camera.1);
        self.animation = None;
        self.generation += 1;
        self.hovered = None;
        self.drag = None;
        self.last_clicked = None;
        self.hits.borrow_mut().targets.clear();
        self.from = self.frame.clone();
        self.transition = Instant::now();
        self.start_motion(cx);
        cx.notify();
    }
    fn set_map_detail(&mut self, detail: usize, cx: &mut Context<Self>) {
        if detail >= MAP_NODE_LIMITS.len() || detail == self.map_detail {
            return;
        }
        self.map_detail = detail;
        self.from = self.frame.clone();
        self.transition = Instant::now();
        self.settled = false;
        self.generation += 1;
        self.start_motion(cx);
        cx.notify();
    }
    #[cfg(feature = "automation")]
    pub(super) fn automate_motion(&mut self, request: &serde_json::Value, cx: &mut Context<Self>) {
        if let Some(limit) = request["node_limit"].as_u64() {
            if let Some(detail) = MAP_NODE_LIMITS
                .iter()
                .position(|&value| value as u64 == limit)
            {
                self.set_map_detail(detail, cx);
            }
        }
        if let Some(motion) = request["motion"].as_bool() {
            self.motion = motion;
        }
        if let Some(orbit) = request["orbit"].as_bool() {
            self.rotating = orbit;
        }
        if !self.motion {
            self.rotating = false;
        }
        self.generation += 1;
        self.start_motion(cx);
        cx.notify();
    }
    #[cfg(feature = "automation")]
    pub(super) fn animation_status(&self) -> serde_json::Value {
        serde_json::json!({"layout": if self.linear {"linear"} else {"orbital"}, "motion": self.motion, "orbit": self.rotating,
            "settled": self.linear || self.settled, "frames": self.published_frames, "worker": self.animation.is_some(),
            "positions": self.frame.vertices.iter().take(512).map(|vertex| vertex.position).collect::<Vec<_>>(),
            "rendered_seeds": if self.linear {&self.presentation.focus.seeds} else {&self.frame.presentation.focus.seeds},
            "map_nodes": self.frame.presentation.maps[self.frame.detail].nodes,
            "map_edges": self.frame.presentation.maps[self.frame.detail].edges,
            "node_limit": MAP_NODE_LIMITS[self.map_detail],
            "linear_nodes": self.presentation.linear.nodes.iter().map(|node| node.index).collect::<Vec<_>>(),
            "linear_edges": self.presentation.linear.edges,
            "zoom": self.zoom, "pan": [f32::from(self.pan.x), f32::from(self.pan.y)]})
    }
    fn fit(&mut self) {
        self.zoom = 1.;
        self.pan = point(px(0.), px(0.));
        if self.linear {
            self.linear_fit_all = true;
        }
    }
    fn hit(&self, position: Point<Pixels>) -> Option<usize> {
        let hits = self.hits.borrow();
        hits.targets
            .iter()
            .find(|(_, bounds)| bounds.contains(&position))
            .and_then(|(index, _)| {
                self.presentation
                    .scene
                    .indices
                    .get(&hits.scene.nodes[*index].symbol.id)
            })
            .copied()
    }
    fn zoom_at(&mut self, factor: f32, anchor: Point<Pixels>) {
        let old = self.zoom;
        self.zoom = (self.zoom * factor).clamp(0.25, 12.);
        let relative = anchor - self.bounds.get().center();
        self.pan = relative - (relative - self.pan) * (self.zoom / old);
        self.interaction = Instant::now();
    }
    fn canvas(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let frame = self.frame.clone();
        let linear = self.linear.then(|| self.presentation.clone());
        let linear_fit_all = self.linear_fit_all;
        let bounds = self.bounds.clone();
        let last_paint = self.last_paint.clone();
        let hits = self.hits.clone();
        let pan = self.pan;
        let zoom = self.zoom;
        let hovered_id = self
            .hovered
            .and_then(|index| self.presentation.scene.nodes.get(index))
            .map(|node| node.symbol.id.clone());
        let palette = current_palette(cx);
        div()
            .id("code-map-canvas")
            .relative()
            .size_full()
            .overflow_hidden()
            .cursor_crosshair()
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(20.));
                if event.modifiers.shift {
                    this.pan += delta;
                } else {
                    this.zoom_at((f32::from(delta.y) * 0.003).exp(), event.position);
                }
                this.interaction = Instant::now();
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.hovered = this.hit(event.position);
                    this.drag = Some((event.position, this.pan));
                    this.interaction = Instant::now();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some((start, pan)) = this.drag {
                    this.pan = pan + event.position - start;
                    this.interaction = Instant::now();
                    cx.notify();
                } else {
                    let hovered = this.hit(event.position);
                    if hovered != this.hovered {
                        this.hovered = hovered;
                        this.interaction = Instant::now();
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, cx| {
                    if let Some((start, _)) = this.drag.take() {
                        let delta = event.position - start;
                        if f32::from(delta.x).abs() + f32::from(delta.y).abs() < 5. {
                            // Pinning can relocate a node before the second click.
                            let node = if event.click_count > 1 {
                                this.last_clicked
                                    .as_ref()
                                    .and_then(|id| this.presentation.scene.indices.get(id))
                                    .copied()
                            } else {
                                this.hit(event.position)
                            };
                            this.last_clicked = node
                                .and_then(|index| this.presentation.scene.nodes.get(index))
                                .map(|node| node.symbol.id.clone());
                            if let Some(node) = node {
                                cx.emit(Selected {
                                    node,
                                    open: event.click_count > 1,
                                });
                            }
                        }
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.drag = None;
                    cx.notify();
                }),
            )
            .on_hover(cx.listener(|this, inside, _, cx| {
                if !inside {
                    this.hovered = None;
                    cx.notify();
                }
            }))
            .child(
                canvas(
                    move |value, _, _| {
                        bounds.set(value);
                    },
                    move |bounds, _, window, cx| {
                        last_paint.set(Instant::now());
                        if let Some(presentation) = &linear {
                            let targets = paint_linear(presentation, LinearViewport {bounds, pan, zoom, fit_all: linear_fit_all, hovered: hovered_id.as_deref()}, &palette, window, cx);
                            *hits.borrow_mut() = HitMap {scene: presentation.scene.clone(), targets};
                            return;
                        }
                        let presentation = &frame.presentation;
                        let scene = &presentation.scene;
                        let layout = &presentation.maps[frame.detail];
                        let scale = fit_scale(bounds) * zoom;
                        let center = bounds.center() + pan;
                        let hover = hovered_id
                            .as_ref()
                            .and_then(|id| scene.indices.get(id))
                            .copied();
                        let mut targets =
                            Vec::with_capacity(layout.nodes.len() + LABEL_BUDGET);
                        window.with_content_mask(Some(ContentMask { bounds }), |window| {
                            for radius in [205., 315.] {
                                paint_orbit(
                                    center,
                                    radius * scale,
                                    palette.edge.opacity(0.10),
                                    window,
                                );
                            }
                            let points: Vec<_> = frame
                                .vertices
                                .iter()
                                .map(|vertex| {
                                    center
                                        + point(
                                            px(vertex.position.0 * scale),
                                            px(vertex.position.1 * scale),
                                        )
                                })
                                .collect();
                            for &index in &layout.edges {
                                let edge = &scene.edges[index];
                                let (Some(&from), Some(&to)) = (
                                    layout.slots.get(&(edge.caller as usize)).and_then(|&slot| points.get(slot)),
                                    layout.slots.get(&(edge.callee as usize)).and_then(|&slot| points.get(slot)),
                                ) else {
                                    continue;
                                };
                                let area = Bounds::from_corners(
                                    point(from.x.min(to.x) - px(40.), from.y.min(to.y) - px(40.)),
                                    point(from.x.max(to.x) + px(40.), from.y.max(to.y) + px(40.)),
                                );
                                if !area.intersects(&bounds) {
                                    continue;
                                }
                                let role = presentation.roles[edge.caller as usize]
                                    .max(presentation.roles[edge.callee as usize]);
                                let color = role_color(role, &palette).opacity(0.55);
                                paint_edge(
                                    from,
                                    to,
                                    color,
                                    true,
                                    presentation.edges[index] == BASELINE,
                                    window,
                                );
                            }
                            let mut labels = HashSet::new();
                            let mut label_count = 0;
                            for (slot, &index) in layout.nodes.iter().enumerate() {
                                let position = points[slot];
                                if !bounds.contains(&position) {
                                    continue;
                                }
                                let node = &scene.nodes[index];
                                let role = presentation.roles[index];
                                let hovered = hover == Some(index);
                                let opacity = if hovered {
                                    1.
                                } else {
                                    frame.vertices[slot].opacity
                                };
                                let color = role_color(role, &palette).opacity(opacity);
                                let radius = if role == 1 {
                                    5.
                                } else if role > 0 || hovered {
                                    3.5
                                } else {
                                    2.4
                                };
                                if role == 1 || hovered {
                                    for (radius, opacity) in
                                        [(24., 0.025), (15., 0.045), (9., 0.09)]
                                    {
                                        paint_dot(position, radius, color.opacity(opacity), window);
                                    }
                                }
                                paint_dot(position, radius, color, window);
                                let boundary = has_boundary(node);
                                if boundary {
                                    paint_dot(
                                        position + point(px(5.), px(-6.)),
                                        1.8,
                                        palette.warn.opacity(opacity),
                                        window,
                                    );
                                }
                                if node.symbol.changed || node.snapshots == BASELINE {
                                    window.paint_quad(
                                        outline(
                                            Bounds::new(
                                                position - point(px(radius + 3.), px(radius + 3.)),
                                                size(
                                                    px((radius + 3.) * 2.),
                                                    px((radius + 3.) * 2.),
                                                ),
                                            ),
                                            color,
                                            if node.snapshots == BASELINE {
                                                BorderStyle::Dashed
                                            } else {
                                                BorderStyle::Solid
                                            },
                                        )
                                        .corner_radii(px(radius + 3.)),
                                    );
                                }
                                targets.push((
                                    index,
                                    Bounds::new(
                                        position - point(px(9.), px(9.)),
                                        size(px(18.), px(18.)),
                                    ),
                                ));
                                if label_count >= LABEL_BUDGET {
                                    continue;
                                }
                                let (label, length) = &presentation.labels[index];
                                let font_size = if role == 1 { 12. } else { 10.5 };
                                let width = *length as f32 * font_size * 0.61 + 8.;
                                let mut origin = position
                                    + if role == 1 {
                                        point(px(-width / 2.), px(14.))
                                    } else {
                                        point(px(10.), px(-7.))
                                    };
                                if origin.x + px(width) > bounds.right() - px(6.) {
                                    origin.x = position.x - px(width + 10.);
                                }
                                origin.x = origin.x.max(bounds.left() + px(6.));
                                let rectangle = Bounds::new(
                                    origin - point(px(3.), px(2.)),
                                    size(px(width), px(19.)),
                                );
                                let cells = label_cells(rectangle);
                                if label_count < LABEL_BUDGET
                                    && (hovered
                                        || role == 1
                                        || cells.iter().all(|cell| !labels.contains(cell)))
                                {
                                    labels.extend(cells);
                                    window.paint_quad(
                                        fill(rectangle, palette.well.opacity(0.82))
                                            .corner_radii(px(3.)),
                                    );
                                    paint_text(
                                        label,
                                        origin,
                                        px(font_size),
                                        if role == 1 || hovered {
                                            palette.text
                                        } else {
                                            palette.text.opacity(opacity * 0.85)
                                        },
                                        window,
                                        cx,
                                    );
                                    targets.push((index, rectangle));
                                    label_count += 1;
                                }
                            }
                            let limited = layout.nodes.len() < presentation.linear.nodes.len()
                                || layout.edges.len() < presentation.linear.edges.len();
                            let caption = if limited {
                                format!("Showing {} of {} active symbols · {} of {} connections · increase Detail or explore Linear map",
                                    layout.nodes.len(), presentation.linear.nodes.len(), layout.edges.len(), presentation.linear.edges.len())
                            } else {
                                format!("{} active symbols · {} connections · unrelated code hidden", layout.nodes.len(), layout.edges.len())
                            };
                            paint_text(&caption, bounds.origin + point(sp(12.), sp(10.)), sp(10.), palette.text_dim, window, cx);
                        });
                        *hits.borrow_mut() = HitMap {
                            scene: scene.clone(),
                            targets,
                        };
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }
}
impl Render for GraphView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.linear
            && ((self.rotating && self.motion && self.hovered.is_none() && self.drag.is_none())
                || !self.settled)
        {
            self.start_motion(cx);
        }
        let palette = current_palette(cx);
        let toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(sp(3.))
            .px(sp(8.))
            .py(sp(3.))
            .child(
                button("impact-map", "Map").selected(!self.linear)
                    .tooltip("Map: show the active symbol or edits and their connected paths; unrelated code stays hidden")
                    .on_click(cx.listener(|this, _, _, cx| this.set_linear(false, cx))),
            )
            .child(
                button(
                    "impact-linear",
                    if self.linear {
                        "● Linear map"
                    } else {
                        "Linear map"
                    },
                )
                .selected(self.linear).tooltip("Linear map: active symbol or edits and their connected paths")
                .on_click(cx.listener(|this, _, _, cx| this.set_linear(true, cx))),
            )
            .child(div().flex_1())
            .child(
                button("impact-fit", "Fit")
                    .tooltip(if self.linear {
                        "Fit all active paths"
                    } else {
                        "Fit the active map"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.fit();
                        cx.notify();
                    })),
            )
            .child(
                button("impact-minus", "Zoom out").on_click(cx.listener(|this, _, _, cx| {
                    this.zoom_at(0.8, this.bounds.get().center());
                    cx.notify();
                })),
            )
            .child(
                button("impact-plus", "Zoom in").on_click(cx.listener(|this, _, _, cx| {
                    this.zoom_at(1.25, this.bounds.get().center());
                    cx.notify();
                })),
            )
            .when(!self.linear, |toolbar| {
                toolbar
                    .child(button("impact-detail", format!("Detail: {}", MAP_NODE_LIMITS[self.map_detail]))
                        .tooltip("Limit visible symbols to 128, 256, or 512. Keeps edited symbols and nearest connected paths first; the full analysis is unchanged.")
                        .on_click(cx.listener(|this, _, _, cx| this.set_map_detail((this.map_detail + 1) % MAP_NODE_LIMITS.len(), cx))))
                    .child(
                        button(
                            "impact-motion",
                            if self.motion {
                                "Motion on"
                            } else {
                                "Motion off"
                            },
                        )
                        .selected(self.motion)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.motion = !this.motion;
                            if !this.motion {
                                this.rotating = false;
                            }
                            this.generation += 1;
                            this.start_motion(cx);
                            cx.notify();
                        })),
                    )
                    .child(
                        button(
                            "impact-orbit",
                            if self.rotating {
                                "Orbit on"
                            } else {
                                "Orbit off"
                            },
                        )
                        .selected(self.rotating)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.rotating = !this.rotating;
                            if this.rotating {
                                this.motion = true;
                            }
                            this.generation += 1;
                            this.start_motion(cx);
                            cx.notify();
                        })),
                    )
            });
        let body = if self.presentation.scene.nodes.is_empty() {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(palette.text_dim)
                .child("Index your project to reveal its code map.")
                .into_any_element()
        } else if self.presentation.linear.nodes.is_empty() {
            div().size_full().flex().items_center().justify_center().p(sp(20.))
                .text_color(palette.text_dim)
                .child("Place the cursor in a symbol, choose a symbol, or use All edits to see its connected paths.")
                .into_any_element()
        } else {
            self.canvas(cx)
        };
        let hovered = self
            .hovered
            .and_then(|index| self.presentation.scene.nodes.get(index));
        let explanation = hovered.map(|node| {
            let boundary = &node.current_boundary;
            format!("{} {} · {} dependents\n{} unresolved calls · {} indirect calls · {} unexpanded macros · {} unresolved references\nMissing or excluded sources, conditional compilation, imports and unknown receiver types can leave gaps. Macro bodies are not expanded.",
                node.symbol.kind.label(), node.symbol.name, node.symbol.direct_dependents,
                boundary.unresolved_calls, boundary.indirect_calls, boundary.unexpanded_macros, boundary.unresolved_references)
        });
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(palette.well)
            .child(toolbar)
            .child(
                div()
                    .id("impact-map-body")
                    .flex_1()
                    .min_h_0()
                    .child(body)
                    .when_some(explanation, |body, text| {
                        body.tooltip(ui::Tooltip::text(text))
                    }),
            )
    }
}
struct LinearViewport<'a> {
    bounds: Bounds<Pixels>,
    pan: Point<Pixels>,
    zoom: f32,
    fit_all: bool,
    hovered: Option<&'a str>,
}
fn paint_linear(
    presentation: &Presentation,
    viewport: LinearViewport<'_>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> Vec<(usize, Bounds<Pixels>)> {
    let LinearViewport {
        bounds,
        pan,
        zoom,
        fit_all,
        hovered,
    } = viewport;
    let layout = &presentation.linear;
    let extent = if fit_all {
        layout.extent
    } else {
        (CARD_STEP.0 * 3., CARD_STEP.1 * 3.)
    };
    let scale = ((f32::from(bounds.size.width) - 48.).max(20.) / extent.0)
        .min((f32::from(bounds.size.height) - 90.).max(20.) / extent.1)
        .min(1.2)
        * zoom;
    let offset = if fit_all { layout.center } else { (0., 0.) };
    let center = bounds.center() + pan;
    let rectangle = |slot: usize| {
        let position = layout.nodes[slot].position;
        Bounds::new(
            center
                + point(
                    px((position.0 - offset.0 - CARD_SIZE.0 / 2.) * scale),
                    px((position.1 - offset.1 - CARD_SIZE.1 / 2.) * scale),
                ),
            size(px(CARD_SIZE.0 * scale), px(CARD_SIZE.1 * scale)),
        )
    };
    let mut targets = Vec::new();
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        let mut painted_edges = 0;
        for &index in layout.edges.iter().take(EDGE_BUDGET * 4) {
            if painted_edges == EDGE_BUDGET {
                break;
            }
            let edge = &presentation.scene.edges[index];
            let (Some(from), Some(to)) = (
                layout.slots[edge.caller as usize],
                layout.slots[edge.callee as usize],
            ) else {
                continue;
            };
            let from = rectangle(from);
            let to = rectangle(to);
            let region = Bounds::from_corners(
                point(
                    from.left().min(to.left()) - px(80. * scale),
                    from.top().min(to.top()) - px(80. * scale),
                ),
                point(
                    from.right().max(to.right()) + px(80. * scale),
                    from.bottom().max(to.bottom()) + px(80. * scale),
                ),
            );
            if !region.intersects(&bounds) {
                continue;
            }
            let color = role_color(
                presentation.roles[edge.caller as usize]
                    .max(presentation.roles[edge.callee as usize]),
                palette,
            );
            paint_linear_edge(
                from,
                to,
                color.opacity(0.45),
                presentation.edges[index] == BASELINE,
                scale,
                window,
            );
            painted_edges += 1;
        }
        let mut labels = 0;
        for (slot, card) in layout.nodes.iter().enumerate() {
            let rectangle = rectangle(slot);
            if !rectangle.intersects(&bounds) {
                continue;
            }
            if targets.len() == NODE_BUDGET {
                break;
            }
            let node = &presentation.scene.nodes[card.index];
            let role = presentation.roles[card.index];
            let selected = role == 1 || hovered == Some(node.symbol.id.as_str());
            let color = role_color(role, palette);
            let radius = px(6. * scale);
            window.paint_quad(
                fill(
                    rectangle,
                    palette.node.opacity(if selected { 0.9 } else { 0.45 }),
                )
                .corner_radii(radius),
            );
            window.paint_quad(
                outline(
                    rectangle,
                    color.opacity(if selected { 0.65 } else { 0.20 }),
                    if node.snapshots == BASELINE {
                        BorderStyle::Dashed
                    } else {
                        BorderStyle::Solid
                    },
                )
                .corner_radii(radius),
            );
            let dot = rectangle.origin + point(px(13. * scale), px(18. * scale));
            if selected {
                paint_dot(dot, 7. * scale, color.opacity(0.10), window);
            }
            paint_dot(dot, 2.8 * scale, color, window);
            targets.push((card.index, rectangle));
            if scale < 0.38 || labels == LABEL_BUDGET {
                if has_boundary(node) {
                    paint_dot(
                        rectangle.origin + point(rectangle.size.width - px(6.), px(6.)),
                        2.,
                        palette.warn,
                        window,
                    );
                }
                continue;
            }
            labels += 1;
            let text_bounds = Bounds::new(
                rectangle.origin + point(px(24. * scale), px(8. * scale)),
                size(
                    rectangle.size.width - px(34. * scale),
                    rectangle.size.height - px(12. * scale),
                ),
            );
            window.with_content_mask(
                Some(ContentMask {
                    bounds: text_bounds,
                }),
                |window| {
                    paint_text(
                        &card.title,
                        text_bounds.origin,
                        px((12. * scale).min(22.)),
                        palette.text,
                        window,
                        cx,
                    );
                    paint_text(
                        &card.location,
                        text_bounds.origin + point(px(0.), px(22. * scale)),
                        px((9.5 * scale).min(17.)),
                        palette.text_dim,
                        window,
                        cx,
                    );
                    if !card.status.is_empty() {
                        paint_text(
                            card.status,
                            text_bounds.origin + point(px(0.), px(40. * scale)),
                            px((9. * scale).min(16.)),
                            if has_boundary(node) {
                                palette.warn
                            } else {
                                color
                            },
                            window,
                            cx,
                        );
                    }
                },
            );
        }
        let limited = targets.len() == NODE_BUDGET
            || painted_edges == EDGE_BUDGET
            || layout.edges.len() > EDGE_BUDGET * 4;
        let caption = format!(
            "{} active symbols · {} connections · {}",
            layout.nodes.len(),
            layout.edges.len(),
            if limited {
                "Detail limited · zoom in or focus a function"
            } else {
                "Dependents → focus → dependencies · drag to explore"
            }
        );
        let label_bounds = Bounds::new(bounds.origin, size(bounds.size.width, sp(28.)));
        window.paint_quad(fill(label_bounds, palette.well.opacity(0.94)));
        paint_text(
            &caption,
            bounds.origin + point(sp(12.), sp(8.)),
            sp(10.),
            palette.text_dim,
            window,
            cx,
        );
    });
    targets
}
fn paint_linear_edge(
    from: Bounds<Pixels>,
    to: Bounds<Pixels>,
    color: Rgba,
    baseline: bool,
    scale: f32,
    window: &mut Window,
) {
    let forward = to.left() > from.right();
    let (start, end, control_a, control_b) = if forward {
        let start = point(from.right(), from.center().y);
        let end = point(to.left(), to.center().y);
        let bend = ((end.x - start.x) * 0.5).min(px(100. * scale));
        (
            start,
            end,
            start + point(bend, px(0.)),
            end - point(bend, px(0.)),
        )
    } else {
        let start = point(from.center().x + px(28. * scale), from.top());
        let end = point(to.center().x - px(28. * scale), to.top());
        let top = from.top().min(to.top()) - px(65. * scale);
        (start, end, point(start.x, top), point(end.x, top))
    };
    let mut path = PathBuilder::stroke(px(1.));
    path.move_to(start);
    if baseline {
        for step in 1..=48 {
            let fraction = step as f32 / 48.;
            let remaining = 1. - fraction;
            let point = start * remaining.powi(3)
                + control_a * (3. * remaining.powi(2) * fraction)
                + control_b * (3. * remaining * fraction.powi(2))
                + end * fraction.powi(3);
            if step % 4 < 2 {
                path.move_to(point);
            } else {
                path.line_to(point);
            }
        }
    } else {
        path.cubic_bezier_to(end, control_a, control_b);
    }
    if let Some(path) = path.build().log_err() {
        window.paint_path(path, color);
    }
    let direction = if forward {
        point(px(1.), px(0.))
    } else {
        point(px(0.), px(1.))
    };
    let normal = point(-direction.y, direction.x);
    let tip = end - direction * 2.;
    let mut arrow = PathBuilder::stroke(px(1.));
    arrow.move_to(tip - direction * 4. + normal * 2.5);
    arrow.line_to(tip);
    arrow.line_to(tip - direction * 4. - normal * 2.5);
    if let Some(path) = arrow.build().log_err() {
        window.paint_path(path, color);
    }
}
fn label_cells(bounds: Bounds<Pixels>) -> Vec<(i32, i32)> {
    let left = (f32::from(bounds.left()) / 24.).floor() as i32;
    let right = (f32::from(bounds.right()) / 24.).floor() as i32;
    let top = (f32::from(bounds.top()) / 18.).floor() as i32;
    let bottom = (f32::from(bounds.bottom()) / 18.).floor() as i32;
    (left..=right)
        .flat_map(|x| (top..=bottom).map(move |y| (x, y)))
        .collect()
}
fn has_boundary(node: &GraphNode) -> bool {
    [&node.current_boundary, &node.baseline_boundary]
        .iter()
        .any(|boundary| {
            boundary.unresolved_calls > 0
                || boundary.indirect_calls > 0
                || boundary.unexpanded_macros > 0
                || boundary.unresolved_references > 0
        })
}
fn button(id: &'static str, label: impl Into<SharedString>) -> Button {
    let icon = match id {
        "impact-map" => IconName::Map,
        "impact-linear" => IconName::GalleryVerticalEnd,
        "impact-fit" => IconName::Maximize,
        "impact-minus" => IconName::Minus,
        "impact-plus" => IconName::Plus,
        "impact-detail" => IconName::Inspector,
        "impact-motion" => IconName::Replace,
        _ => IconName::Globe,
    };
    Button::new(id)
        .ghost()
        .small()
        .icon(icon)
        .tooltip(label.into())
}
fn role_color(role: u8, palette: &Palette) -> Rgba {
    match role {
        1 => palette.info,
        2 => palette.warn,
        3 => palette.syn_kw,
        4 => palette.ok,
        _ => palette.text_dim,
    }
}
fn fit_scale(bounds: Bounds<Pixels>) -> f32 {
    ((f32::from(bounds.size.width) - 70.).max(20.) / EXTENT.0)
        .min((f32::from(bounds.size.height) - 50.).max(20.) / EXTENT.1)
        .min(1.6)
}
pub(super) fn paint_dot(position: Point<Pixels>, radius: f32, color: Rgba, window: &mut Window) {
    window.paint_quad(
        fill(
            Bounds::new(
                position - point(px(radius), px(radius)),
                size(px(radius * 2.), px(radius * 2.)),
            ),
            color,
        )
        .corner_radii(px(radius)),
    );
}
fn paint_orbit(center: Point<Pixels>, radius: f32, color: Rgba, window: &mut Window) {
    let mut path = PathBuilder::stroke(px(0.6));
    for step in 0..=72 {
        let angle = step as f32 / 72. * TAU;
        let position = center + point(px(radius * angle.cos()), px(radius * angle.sin() * 0.73));
        if step == 0 {
            path.move_to(position);
        } else {
            path.line_to(position);
        }
    }
    if let Some(path) = path.build().log_err() {
        window.paint_path(path, color);
    }
}
pub(super) fn paint_text(
    text: &str,
    origin: Point<Pixels>,
    size: Pixels,
    color: Rgba,
    window: &mut Window,
    cx: &mut App,
) {
    let run = TextRun {
        len: text.len(),
        font: font(va_gpui_kit::theme::UI_FONT),
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(text.to_owned().into(), size, &[run], None)
        .paint(origin, size * 1.4, TextAlign::Left, None, window, cx)
        .log_err();
}
fn paint_edge(
    start: Point<Pixels>,
    end: Point<Pixels>,
    color: Rgba,
    active: bool,
    baseline: bool,
    window: &mut Window,
) {
    let delta = end - start;
    let length = (f32::from(delta.x).powi(2) + f32::from(delta.y).powi(2))
        .sqrt()
        .max(1.);
    let normal = point(-delta.y, delta.x) * (0.18_f32.min(45. / length));
    let (control_a, control_b) = if start == end {
        (
            start + point(px(-28.), px(-40.)),
            end + point(px(28.), px(-40.)),
        )
    } else {
        (start + delta * 0.33 + normal, start + delta * 0.67 + normal)
    };
    let mut path = PathBuilder::stroke(px(if active { 1.1 } else { 0.6 }));
    path.move_to(start);
    if baseline {
        for step in 1..=32 {
            let fraction = step as f32 / 32.;
            let remaining = 1. - fraction;
            let point = start * remaining.powi(3)
                + control_a * (3. * remaining.powi(2) * fraction)
                + control_b * (3. * remaining * fraction.powi(2))
                + end * fraction.powi(3);
            if step % 4 < 2 {
                path.move_to(point);
            } else {
                path.line_to(point);
            }
        }
    } else {
        path.cubic_bezier_to(end, control_a, control_b);
    }
    if let Some(path) = path.build().log_err() {
        window.paint_path(path, color);
    }
    if active {
        let tangent = end - control_b;
        let length = (f32::from(tangent.x).powi(2) + f32::from(tangent.y).powi(2))
            .sqrt()
            .max(1.);
        let direction = tangent / length;
        let tip = end - direction * 7.;
        let normal = point(-direction.y, direction.x);
        let mut arrow = PathBuilder::stroke(px(1.));
        arrow.move_to(tip - direction * 4. + normal * 2.5);
        arrow.line_to(tip);
        arrow.line_to(tip - direction * 4. - normal * 2.5);
        if let Some(path) = arrow.build().log_err() {
            window.paint_path(path, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EXTENT, Frame, Presentation, Scene, has_boundary};
    use bkpt_protocol::code::{CURRENT, GraphEdge, GraphFocus, GraphNode, Symbol};
    use std::sync::Arc;
    fn nodes(count: usize) -> Vec<GraphNode> {
        (0..count)
            .map(|index| GraphNode {
                symbol: Symbol {
                    kind: Default::default(),
                    direct_dependents: 0,
                    id: index.to_string(),
                    name: index.to_string(),
                    path: "a.c".into(),
                    start_line: index as u32 + 1,
                    end_line: index as u32 + 1,
                    direct_callers: 0,
                    changed: false,
                },
                snapshots: CURRENT,
                baseline_boundary: Default::default(),
                current_boundary: Default::default(),
            })
            .collect()
    }
    fn focused(scene: Arc<Scene>, seed: u32) -> Arc<Presentation> {
        Arc::new(Presentation::new(
            scene,
            GraphFocus {
                seeds: vec![seed],
                ..Default::default()
            },
        ))
    }
    fn chain(count: usize) -> (Arc<Scene>, GraphFocus) {
        let edges = (1..count as u32)
            .map(|index| GraphEdge {
                relation: Default::default(),
                caller: index - 1,
                callee: index,
                snapshots: CURRENT,
            })
            .collect();
        let scene = Arc::new(Scene::build(nodes(count), edges, None));
        let focus = GraphFocus {
            seeds: vec![0],
            downstream: (0..count as u32).map(|index| [index, index]).collect(),
            edges: (0..count.saturating_sub(1) as u32)
                .map(|index| [index, CURRENT as u32])
                .collect(),
            ..Default::default()
        };
        (scene, focus)
    }
    #[test]
    fn map_excludes_unrelated_nodes_edges_and_animation_work() {
        let (small, focus) = chain(4);
        let scene = Arc::new(Scene::build(nodes(40_000), small.edges.clone(), None));
        let presentation = Arc::new(Presentation::new(scene.clone(), focus));
        for (detail, layout) in presentation.maps.iter().enumerate() {
            assert_eq!(layout.nodes, [0, 1, 2, 3]);
            assert_eq!(layout.edges, [0, 1, 2]);
            assert_eq!(
                Frame::settled(presentation.clone(), 0., detail)
                    .vertices
                    .len(),
                4
            );
        }
        let empty = Arc::new(Presentation::new(scene, GraphFocus::default()));
        assert!(
            empty
                .maps
                .iter()
                .all(|layout| layout.nodes.is_empty() && layout.edges.is_empty())
        );
        assert!(Frame::settled(empty, 0., 1).vertices.is_empty());
    }
    #[test]
    fn map_limits_dense_focus_but_preserves_routes_and_finite_positions() {
        let (scene, focus) = chain(40_000);
        let presentation = Arc::new(Presentation::new(scene, focus));
        for (detail, &limit) in super::MAP_NODE_LIMITS.iter().enumerate() {
            let layout = &presentation.maps[detail];
            assert_eq!(layout.nodes.len(), limit);
            assert_eq!(layout.edges.len(), limit - 1);
            assert_eq!(layout.nodes[0], 0);
            for (slot, &index) in layout.nodes.iter().enumerate().skip(1) {
                assert_eq!(slot, index);
                assert!(layout.edges.contains(&(index - 1)));
            }
            assert!(layout.positions.iter().all(|&(x, y)| x.is_finite()
                && y.is_finite()
                && x.abs() < EXTENT.0 / 2.
                && y.abs() < EXTENT.1 / 2.));
            let unique: std::collections::HashSet<_> = layout
                .positions
                .iter()
                .map(|(x, y)| (x.to_bits(), y.to_bits()))
                .collect();
            assert_eq!(unique.len(), limit);
        }
        assert_eq!(presentation.linear.nodes.len(), 40_000);
    }
    #[test]
    fn dense_edges_and_many_edit_seeds_remain_bounded() {
        let count = 600u32;
        let edges: Vec<_> = (0..count)
            .flat_map(|caller| {
                (0..count).map(move |callee| GraphEdge {
                    relation: Default::default(),
                    caller,
                    callee,
                    snapshots: CURRENT,
                })
            })
            .collect();
        let focus = GraphFocus {
            seeds: (0..count).collect(),
            edges: (0..edges.len() as u32)
                .map(|index| [index, CURRENT as u32])
                .collect(),
            ..Default::default()
        };
        let presentation = Presentation::new(
            Arc::new(Scene::build(nodes(count as usize), edges, None)),
            focus,
        );
        for (layout, &limit) in presentation.maps.iter().zip(&super::MAP_NODE_LIMITS) {
            assert_eq!(layout.nodes.len(), limit);
            assert_eq!(layout.edges.len(), limit * 3);
            assert!(layout.edges.iter().all(|&index| {
                let edge = &presentation.scene.edges[index];
                layout.slots.contains_key(&(edge.caller as usize))
                    && layout.slots.contains_key(&(edge.callee as usize))
            }));
        }
    }
    #[test]
    fn interruption_and_reordered_nodes_continue_from_visible_slots() {
        let (scene, focus) = chain(5);
        let first = Frame::settled(
            Arc::new(Presentation::new(scene.clone(), focus.clone())),
            0.,
            1,
        );
        let midway = Frame::interpolate(first.presentation.clone(), &first, 0.4, 0.2, 1);
        let mut reordered = scene.nodes.clone();
        reordered.reverse();
        let edges = scene
            .edges
            .iter()
            .map(|edge| GraphEdge {
                relation: Default::default(),
                caller: 4 - edge.caller,
                callee: 4 - edge.callee,
                snapshots: edge.snapshots,
            })
            .collect();
        let mut remapped = focus;
        remapped.seeds = vec![4];
        for entry in &mut remapped.downstream {
            entry[0] = 4 - entry[0];
        }
        let next = Arc::new(Presentation::new(
            Arc::new(Scene::build(reordered, edges, None)),
            remapped,
        ));
        let resumed = Frame::interpolate(next.clone(), &midway, 0., 0., 1);
        for (old_slot, &old_index) in midway.presentation.maps[1].nodes.iter().enumerate() {
            let id = &midway.presentation.scene.nodes[old_index].symbol.id;
            let index = next.scene.indices[id];
            let slot = next.maps[1].slots[&index];
            assert_eq!(
                resumed.vertices[slot].position,
                midway.vertices[old_slot].position
            );
            assert_eq!(
                next.maps[1].positions[slot],
                first.presentation.maps[1].positions[old_slot]
            );
        }
        let settled = Frame::interpolate(next, &resumed, 1., 0., 1);
        assert_eq!(settled.vertices[0].position, (0., 0.));
        let replacement = focused(settled.presentation.scene.clone(), 1);
        let moved = Frame::interpolate(replacement, &settled, 0.5, 0., 1);
        assert_eq!(moved.vertices.len(), 1);
    }
    #[test]
    fn map_prioritizes_multiple_seeds_and_retains_cycles_and_boundary_evidence() {
        let mut nodes = nodes(600);
        nodes[599].snapshots = bkpt_protocol::code::BASELINE;
        nodes[599].baseline_boundary.unresolved_calls = 2;
        let mut edges = vec![GraphEdge {
            relation: Default::default(),
            caller: 599,
            callee: 599,
            snapshots: CURRENT | bkpt_protocol::code::BASELINE,
        }];
        edges.extend((1..599).map(|index| GraphEdge {
            relation: Default::default(),
            caller: 0,
            callee: index,
            snapshots: CURRENT,
        }));
        let focus = GraphFocus {
            seeds: vec![0, 599],
            downstream: (1..599).map(|index| [index, 1]).collect(),
            edges: (0..edges.len() as u32)
                .map(|index| {
                    [
                        index,
                        if index == 0 {
                            bkpt_protocol::code::BASELINE as u32
                        } else {
                            CURRENT as u32
                        },
                    ]
                })
                .collect(),
            ..Default::default()
        };
        let presentation = Presentation::new(Arc::new(Scene::build(nodes, edges, None)), focus);
        let layout = &presentation.maps[1];
        assert_eq!(&layout.nodes[..2], &[0, 599]);
        assert!(layout.edges.contains(&0));
        assert_eq!(presentation.edges[0], bkpt_protocol::code::BASELINE);
        assert!(has_boundary(&presentation.scene.nodes[599]));
    }

    #[test]
    fn linear_map_excludes_unrelated_nodes_and_keeps_only_proven_focus_edges() {
        let edges = [(0, 1), (1, 2), (2, 3), (0, 4), (4, 2)]
            .into_iter()
            .map(|(caller, callee)| GraphEdge {
                relation: Default::default(),
                caller,
                callee,
                snapshots: CURRENT,
            })
            .collect();
        let scene = Arc::new(Scene::build(nodes(5), edges, None));
        let presentation = Presentation::new(
            scene.clone(),
            GraphFocus {
                seeds: vec![2],
                upstream: vec![[0, 2], [1, 1], [2, 0]],
                downstream: vec![[2, 0], [3, 1]],
                edges: vec![
                    [0, CURRENT as u32],
                    [1, CURRENT as u32],
                    [2, CURRENT as u32],
                ],
                ..Default::default()
            },
        );
        assert_eq!(
            presentation
                .linear
                .nodes
                .iter()
                .map(|node| node.index)
                .collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        assert_eq!(presentation.linear.edges, [0, 1, 2]);
        assert!(presentation.linear.slots[4].is_none());
        let positions: Vec<_> = presentation
            .linear
            .nodes
            .iter()
            .map(|node| node.position.0)
            .collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(presentation.linear.nodes[2].position, (0., 0.));
        assert!(
            Presentation::new(scene, GraphFocus::default())
                .linear
                .nodes
                .is_empty()
        );
    }

    #[test]
    fn linear_map_keeps_multiple_edits_cycles_and_baseline_boundaries() {
        let mut nodes = nodes(5);
        nodes[0].snapshots = bkpt_protocol::code::BASELINE;
        nodes[0].baseline_boundary.unresolved_calls = 2;
        nodes[1].symbol.changed = true;
        let edges = [(0, 1), (1, 1), (1, 2), (2, 1), (2, 3)]
            .into_iter()
            .map(|(caller, callee)| GraphEdge {
                relation: Default::default(),
                caller,
                callee,
                snapshots: CURRENT | bkpt_protocol::code::BASELINE,
            })
            .collect();
        let scene = Arc::new(Scene::build(nodes, edges, None));
        let presentation = Presentation::new(
            scene,
            GraphFocus {
                seeds: vec![1, 2],
                upstream: vec![[0, 1], [1, 0], [2, 0]],
                downstream: vec![[1, 0], [2, 0], [3, 1]],
                edges: vec![
                    [0, bkpt_protocol::code::BASELINE as u32],
                    [1, CURRENT as u32],
                    [2, CURRENT as u32],
                    [3, CURRENT as u32],
                    [4, CURRENT as u32],
                ],
                ..Default::default()
            },
        );
        assert_eq!(presentation.linear.edges.len(), 5);
        assert_eq!(presentation.linear.nodes.len(), 4);
        assert!(presentation.linear.nodes[0].status.contains("Removed"));
        assert!(presentation.linear.nodes[0].status.contains("Incomplete"));
        let first_seed = &presentation.linear.nodes[presentation.linear.slots[1].unwrap()];
        let second_seed = &presentation.linear.nodes[presentation.linear.slots[2].unwrap()];
        assert_eq!(first_seed.position.0, 0.);
        assert_eq!(second_seed.position.0, 0.);
        assert!((first_seed.position.1 - second_seed.position.1).abs() > super::CARD_SIZE.1);
        assert_eq!(first_seed.status, "Edited");
        assert_eq!(presentation.edges[0], bkpt_protocol::code::BASELINE);
    }

    #[test]
    fn linear_positions_are_stable_when_graph_indices_change() {
        let original = nodes(40);
        let focus = GraphFocus {
            seeds: vec![20],
            upstream: (0..20).map(|index| [index, 1 + index % 3]).collect(),
            downstream: (21..40).map(|index| [index, 1 + index % 3]).collect(),
            ..Default::default()
        };
        let first = Presentation::new(
            Arc::new(Scene::build(original.clone(), Vec::new(), None)),
            focus.clone(),
        );
        let mut reversed = original;
        reversed.reverse();
        let mut remapped = focus;
        remapped.seeds = vec![19];
        for pair in remapped.upstream.iter_mut().chain(&mut remapped.downstream) {
            pair[0] = 39 - pair[0];
        }
        let second =
            Presentation::new(Arc::new(Scene::build(reversed, Vec::new(), None)), remapped);
        for card in &first.linear.nodes {
            let index = second.scene.indices[&first.scene.nodes[card.index].symbol.id];
            assert_eq!(
                card.position,
                second.linear.nodes[second.linear.slots[index].unwrap()].position
            );
        }
    }

    #[test]
    fn large_linear_focus_preserves_nodes_without_overlapping_cards() {
        let count = 40_000;
        let scene = Arc::new(Scene::build(nodes(count), Vec::new(), None));
        let presentation = Presentation::new(
            scene,
            GraphFocus {
                seeds: vec![0],
                upstream: (1..count as u32).map(|index| [index, 1]).collect(),
                ..Default::default()
            },
        );
        assert_eq!(presentation.linear.nodes.len(), count);
        for pair in presentation.linear.nodes.windows(2) {
            assert!(
                pair[0].position.0 != pair[1].position.0
                    || (pair[0].position.1 - pair[1].position.1).abs() >= super::CARD_STEP.1
            );
        }
        assert!(
            presentation.linear.extent.0.is_finite() && presentation.linear.extent.1.is_finite()
        );
    }
}
