// SPDX-License-Identifier: GPL-3.0-or-later

//! Experimental view of a knowledge pack's capability graph.
//!
//! Every node and relation comes from the catalog through `bkpt-fw`. Nothing
//! here names a chip, a peripheral or a pin: groups, labels and colours are
//! derived from whatever records the catalog returns.

use crate::{
    code_impact_graph::{paint_dot, paint_text},
    firmware::{self, Firmware, Source},
    radial::{LABEL_ADVANCE, faded, hit_test, paint_arc, paint_line, paint_ring_name, zoomed},
};
use bkpt_firmware_client::{
    command::{self, QUERY_TIMEOUT},
    graph::{Arrangement, CapabilityGraph, NodeKind, Relation, Target},
};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, IconName, Selectable, Sizable,
    button::{Button, ButtonVariants},
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use util::ResultExt as _;
use va_gpui_kit::theme::{Palette, current_palette, sp};

/// How the records are placed. Rings organise by kind and group; Network lets
/// the links pull related records together.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Arrange {
    Rings,
    Network,
}

impl Arrange {
    /// The drawing area a unit square maps onto at zoom 1. Rings stay round.
    fn extent(self) -> (f32, f32) {
        match self {
            Self::Rings => (1000., 1000.),
            Self::Network => (1400., 1000.),
        }
    }
}
/// Labels are drawn most-connected first and skipped where they would cover
/// one already drawn, so zooming in reveals more names. The cap bounds the
/// text shaped per frame on a very large catalog.
const LABELS_PER_FRAME: usize = 400;
const LABEL_SIZE: f32 = 10.5;
/// The largest size of a name set along a ring.
const RING_NAME_SIZE: f32 = 11.;
const ZONE_NAME_SIZE: f32 = 13.;

struct Loaded {
    firmware: Firmware,
    graph: Arc<CapabilityGraph>,
    network: Arc<Vec<(f32, f32)>>,
    rings: Arc<Arrangement>,
    labels: Arc<Vec<String>>,
    label_order: Arc<Vec<usize>>,
}

enum Status {
    /// Several chips of the workspace have a catalog and none is chosen yet.
    Choose,
    Loading(SharedString),
    Ready,
    /// Setup is incomplete or a query failed; the message says what to do.
    Unavailable(SharedString),
}

pub struct CapabilityGraphView {
    status: Status,
    source: Option<Source>,
    qualification: Vec<String>,
    /// The catalog targets of the chips this workspace uses; only these are
    /// offered.
    choices: Vec<ChipTarget>,
    chosen: Option<usize>,
    graph: Arc<CapabilityGraph>,
    arrange: Arrange,
    network: Arc<Vec<(f32, f32)>>,
    rings: Arc<Arrangement>,
    labels: Arc<Vec<String>>,
    /// Node indices, most connected first: the order labels claim space in.
    label_order: Arc<Vec<usize>>,
    show_candidates: bool,
    hidden_groups: BTreeSet<String>,
    selected: Option<usize>,
    hovered: Option<usize>,
    zoom: f32,
    pan: Point<Pixels>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    hits: Rc<RefCell<Vec<(usize, Point<Pixels>, f32)>>>,
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
    generation: u64,
    cancelled: Arc<AtomicBool>,
    task: Option<Task<()>>,
}

fn query(
    firmware: &Firmware,
    cancelled: &AtomicBool,
) -> impl FnMut(&[String]) -> anyhow::Result<serde_json::Value> {
    let working_directory = firmware.runtime.directory.clone();
    let tool = firmware.tool.clone();
    move |arguments: &[String]| {
        let reviewed = command::review(arguments)?;
        Ok(tool
            .run(&reviewed, &working_directory, QUERY_TIMEOUT, cancelled)?
            .value)
    }
}

/// A catalog target of a chip the workspace uses, as the view offers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChipTarget {
    pub(crate) route: String,
    pub(crate) target: String,
    /// The part the catalog names for the target.
    pub(crate) part: String,
}

/// The capability catalogs the firmware tools can read now.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    /// Every target of every catalog, with the route of its catalog.
    pub(crate) targets: Vec<(String, Target)>,
    /// The SHA-256 of each catalog, by its route.
    pub(crate) digests: HashMap<String, String>,
    /// What could not be listed.
    pub(crate) problems: Option<String>,
}

/// The engineer chose another firmware bundle, so any catalog can differ.
pub(crate) struct BundleChanged;
impl Global for BundleChanged {}

#[cfg(test)]
pub(crate) fn catalog_targets(cancelled: &AtomicBool) -> Result<(Vec<(String, Target)>, Option<String>), String> {
    let listing = list_catalogs(cancelled)?;
    Ok((listing.targets, listing.problems))
}

/// Blocking: every target of every installed capability catalog, read
/// through `bkpt-fw`, which names the catalogs in the order of their routes.
/// A chosen bundle takes the place of all installed packs, so the two are
/// never listed together.
pub(crate) fn list_catalogs(cancelled: &AtomicBool) -> Result<Listing, String> {
    let settings = firmware::load_settings(&firmware::settings_path())?;
    let firmware = firmware::resolve(&settings, None, &firmware::data_directory(), cancelled)?;
    let describe = |error: anyhow::Error| format!("{error:#}");
    let mut run = query(&firmware, cancelled);
    let listing = run(&["routes".to_owned()]).map_err(describe)?;
    let mut found = Listing::default();
    let mut problems = match firmware.source {
        Source::Catalogs => firmware.readiness.discovery.clone(),
        _ => Vec::new(),
    };
    for route in listing["architecture_catalogs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|route| route.as_str())
    {
        match bkpt_firmware_client::graph::listing(&mut run, route) {
            Ok((targets, digest)) => {
                found.targets.extend(targets.into_iter().map(|target| (route.to_owned(), target)));
                found.digests.insert(route.to_owned(), digest);
            }
            Err(error) if matches!(firmware.source, Source::Catalogs) && !cancelled.load(Ordering::Relaxed) => {
                problems.push(format!("Check catalog {route} ({error:#})"));
            }
            Err(error) => return Err(describe(error)),
        }
    }
    found.problems = (!problems.is_empty()).then(|| problems.join("\n"));
    Ok(found)
}

/// Blocking: resolves the tools, verifies a new bundle and pages the catalog
/// of one target.
pub(crate) fn read(route: &str, target: &str, cancelled: &AtomicBool) -> Result<(Firmware, CapabilityGraph), String> {
    let settings = firmware::load_settings(&firmware::settings_path())?;
    let firmware = firmware::resolve(&settings, None, &firmware::data_directory(), cancelled)?;
    let mut run = query(&firmware, cancelled);
    let graph = CapabilityGraph::load(&mut run, route, target).map_err(|error| format!("{error:#}"))?;
    drop(run);
    Ok((firmware, graph))
}

/// Blocking: `read` with the pictures of the view.
fn load(route: String, target: String, show_candidates: bool, cancelled: &AtomicBool) -> Result<Loaded, String> {
    let (firmware, graph) = read(&route, &target, cancelled)?;
    let network = graph.layout(show_candidates, cancelled);
    let rings = graph.rings();
    let labels = graph.labels();
    let mut label_order: Vec<usize> = (0..graph.nodes.len()).collect();
    label_order.sort_by_key(|node| {
        let links = graph
            .neighbours(*node)
            .filter(|(edge, _)| {
                graph
                    .edges
                    .get(*edge)
                    .is_some_and(|edge| !edge.relation.is_candidate())
            })
            .count();
        (std::cmp::Reverse(links), *node)
    });
    Ok(Loaded {
        firmware,
        graph: Arc::new(graph),
        network: Arc::new(network),
        rings: Arc::new(rings),
        labels: Arc::new(labels),
        label_order: Arc::new(label_order),
    })
}

fn group_color(groups: &[String], group: &str, palette: &Palette) -> Rgba {
    let colors = [
        palette.info,
        palette.ok,
        palette.warn,
        palette.syn_kw,
        palette.syn_fn,
        palette.syn_type,
        palette.syn_str,
        palette.syn_num,
        palette.syn_prop,
        palette.danger,
    ];
    let index = groups.iter().position(|name| name == group).unwrap_or(0);
    colors
        .get(index % colors.len())
        .copied()
        .unwrap_or(palette.text_dim)
}

fn node_radius(kind: NodeKind) -> f32 {
    match kind {
        NodeKind::Capability => 7.,
        NodeKind::Implementation => 5.5,
        NodeKind::Resource => 4.5,
    }
}

/// Closing the panel stops the catalog read and layout it started.
impl Drop for CapabilityGraphView {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl CapabilityGraphView {
    pub(super) fn refresh_catalog(&mut self, route: &str, cx: &mut Context<Self>) {
        if self.chosen.and_then(|index| self.choices.get(index)).is_some_and(|choice| choice.route == route) {
            self.reload(cx);
        }
    }

    pub(super) fn update_catalog_choices(&mut self, choices: Vec<ChipTarget>, cx: &mut Context<Self>) {
        if self.choices == choices {
            return;
        }
        let active = self.chosen.and_then(|index| self.choices.get(index));
        let chosen = active.and_then(|target| {
            choices.iter().position(|choice| choice.route == target.route && choice.target == target.target)
        });
        self.choose(choices, chosen, cx);
    }

    /// The catalog of one of `choices`: `chosen`, or the engineer picks one.
    pub(crate) fn new(choices: Vec<ChipTarget>, chosen: Option<usize>, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            status: Status::Choose,
            source: None,
            qualification: Vec::new(),
            choices,
            chosen,
            graph: Arc::new(CapabilityGraph::default()),
            arrange: Arrange::Rings,
            network: Arc::new(Vec::new()),
            rings: Arc::new(Arrangement::default()),
            labels: Arc::new(Vec::new()),
            label_order: Arc::new(Vec::new()),
            show_candidates: false,
            hidden_groups: BTreeSet::new(),
            selected: None,
            hovered: None,
            zoom: 1.,
            pan: Point::default(),
            bounds: Rc::new(Cell::new(Bounds::default())),
            hits: Rc::new(RefCell::new(Vec::new())),
            drag: None,
            generation: 0,
            cancelled: Arc::new(AtomicBool::new(false)),
            task: None,
        };
        view.reload(cx);
        view
    }

    /// Offers the chips of the workspace again, with `chosen` open. The open
    /// catalog stays when it is still the one chosen.
    pub(crate) fn choose(&mut self, choices: Vec<ChipTarget>, chosen: Option<usize>, cx: &mut Context<Self>) {
        let before = self.chosen.and_then(|index| self.choices.get(index)).cloned();
        self.choices = choices;
        self.chosen = chosen;
        let after = self.chosen.and_then(|index| self.choices.get(index)).cloned();
        if before != after || chosen.is_none() {
            self.reload(cx);
        } else {
            cx.notify();
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        // A newer request supersedes the running one and stops its subprocess.
        self.cancelled.store(true, Ordering::Relaxed);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.cancelled = cancelled.clone();
        self.generation += 1;
        let generation = self.generation;
        let Some(chip) = self.chosen.and_then(|index| self.choices.get(index)).cloned() else {
            self.status = Status::Choose;
            self.task = None;
            cx.notify();
            return;
        };
        self.status = Status::Loading("Reading the capability catalog".into());
        let (route, target, show_candidates) = (chip.route, chip.target, self.show_candidates);
        self.task = Some(cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move { load(route, target, show_candidates, &cancelled) })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match loaded {
                    Ok(loaded) => {
                        let same_graph = this.graph.catalog_sha256 == loaded.graph.catalog_sha256
                            && this.graph.target == loaded.graph.target;
                        this.source = Some(loaded.firmware.source);
                        this.qualification = loaded.firmware.qualification;
                        this.graph = loaded.graph;
                        this.network = loaded.network;
                        this.rings = loaded.rings;
                        this.labels = loaded.labels;
                        this.label_order = loaded.label_order;
                        if !same_graph {
                            this.selected = None;
                            this.hidden_groups.clear();
                            this.zoom = 1.;
                            this.pan = Point::default();
                        }
                        this.hovered = None;
                        this.status = Status::Ready;
                    }
                    Err(message) => this.status = Status::Unavailable(message.into()),
                }
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
    }

    fn choose_bundle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose firmware bundle folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(path) = paths.first().cloned()
            {
                this.update(cx, |this, cx| this.use_bundle(path, cx)).log_err();
            }
        })
        .detach();
    }

    fn use_bundle(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.status = Status::Loading("Saving the bundle choice".into());
        cx.notify();
        // Settings may live on a slow or redirected folder; keep that off the UI thread.
        self.task = Some(cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    let settings_path = firmware::settings_path();
                    let mut settings = firmware::load_settings(&settings_path)?;
                    settings.bundle = Some(path);
                    firmware::save_settings(&settings_path, &settings)
                })
                .await;
            this.update(cx, |this, cx| match saved {
                Ok(()) => {
                    this.reload(cx);
                    cx.set_global(BundleChanged);
                }
                Err(message) => {
                    this.status = Status::Unavailable(message.into());
                    cx.notify();
                }
            })
            .log_err();
        }));
    }

    fn select(&mut self, node: Option<usize>, cx: &mut Context<Self>) {
        self.selected = node;
        cx.notify();
    }

    fn visible(&self, node: usize) -> bool {
        self.graph
            .nodes
            .get(node)
            .is_some_and(|record| !self.hidden_groups.contains(&record.group))
    }

    fn hit(&self, position: Point<Pixels>) -> Option<usize> {
        hit_test(&self.hits.borrow(), position)
    }

    fn zoom_at(&mut self, factor: f32, anchor: Point<Pixels>) {
        (self.zoom, self.pan) = zoomed(self.zoom, self.pan, factor, anchor, self.bounds.get().center());
    }

    fn canvas(&mut self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let graph = self.graph.clone();
        let arrange = self.arrange;
        let rings = self.rings.clone();
        let network = self.network.clone();
        let extent = arrange.extent();
        let labels = self.labels.clone();
        let label_order = self.label_order.clone();
        let bounds = self.bounds.clone();
        let hits = self.hits.clone();
        let (pan, zoom) = (self.pan, self.zoom);
        let (selected, hovered) = (self.selected, self.hovered);
        let show_candidates = self.show_candidates;
        let hidden = self.hidden_groups.clone();
        let groups = graph.groups();
        div()
            .id("capability-graph-canvas")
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
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.drag = Some((event.position, this.pan));
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some((start, pan)) = this.drag {
                    this.pan = pan + event.position - start;
                    cx.notify();
                } else {
                    let hovered = this.hit(event.position);
                    if hovered != this.hovered {
                        this.hovered = hovered;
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
                            let node = this.hit(event.position);
                            this.select(node, cx);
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
            .child(
                canvas(
                    move |value, _, _| bounds.set(value),
                    move |bounds, _, window, cx| {
                        let positions = match arrange {
                            Arrange::Rings => &rings.positions,
                            Arrange::Network => &*network,
                        };
                        let scale = ((f32::from(bounds.size.width) - 60.).max(20.) / extent.0)
                            .min((f32::from(bounds.size.height) - 60.).max(20.) / extent.1)
                            * zoom;
                        let center = bounds.center() + pan;
                        let on_canvas = |(x, y): (f32, f32)| {
                            center
                                + point(
                                    px((x - 0.5) * extent.0 * scale),
                                    px((y - 0.5) * extent.1 * scale),
                                )
                        };
                        let place = |node: usize| positions.get(node).copied().map(on_canvas);
                        let shown = |node: usize| {
                            graph
                                .nodes
                                .get(node)
                                .is_some_and(|record| !hidden.contains(&record.group))
                        };
                        let focus = selected.or(hovered);
                        // Space already taken by names; record names keep clear of it.
                        let mut claimed: Vec<Bounds<Pixels>> = Vec::new();
                        if arrange == Arrange::Rings {
                            let middle = on_canvas((0.5, 0.5));
                            let reach = |radius: f32| radius * extent.0 * scale;
                            let quiet = if focus.is_some() { 0.5 } else { 1. };
                            // Outermost zone first, so each inner one tints its own disc.
                            let tints = [palette.info, palette.warn, palette.ok];
                            for (index, zone) in rings.zones.iter().enumerate().rev() {
                                let tint = tints.get(index % tints.len()).copied().unwrap_or(palette.text_dim);
                                let radius = reach(zone.radius);
                                paint_dot(middle, radius, faded(tint, 0.045), window);
                                paint_arc(middle, radius, (0., std::f32::consts::TAU), 0.8, faded(tint, 0.22), window);
                                // The zone's name sits just inside its edge, opposite the ring names.
                                claimed.extend(paint_ring_name(
                                    &zone.name,
                                    middle,
                                    radius - ZONE_NAME_SIZE,
                                    std::f32::consts::PI,
                                    1.2,
                                    ZONE_NAME_SIZE,
                                    faded(tint, 0.75 * quiet),
                                    bounds,
                                    window,
                                    cx,
                                ));
                            }
                            for ring in &rings.rings {
                                let radius = reach(ring.radius);
                                let lone = (ring.arcs.len() == 1)
                                    .then(|| ring.arcs.first())
                                    .flatten()
                                    .map(|arc| group_color(&groups, &arc.group, &palette));
                                claimed.extend(paint_ring_name(
                                    &ring.name.text,
                                    middle,
                                    radius,
                                    ring.name.turn,
                                    ring.name.room,
                                    RING_NAME_SIZE,
                                    faded(lone.unwrap_or(palette.text_dim), 0.95 * quiet),
                                    bounds,
                                    window,
                                    cx,
                                ));
                                for arc in &ring.arcs {
                                    let hidden_group = hidden.contains(&arc.group);
                                    let color = group_color(&groups, &arc.group, &palette);
                                    let strength = if hidden_group { 0.15 } else { quiet };
                                    paint_arc(middle, radius, (arc.from, arc.to), 1.2, faded(color, 0.6 * strength), window);
                                    if let Some(name) = &arc.name {
                                        claimed.extend(paint_ring_name(
                                            &name.text,
                                            middle,
                                            radius,
                                            name.turn,
                                            name.room,
                                            RING_NAME_SIZE,
                                            faded(color, 0.95 * strength),
                                            bounds,
                                            window,
                                            cx,
                                        ));
                                    }
                                }
                            }
                        }
                        let neighbours: BTreeSet<usize> = focus
                            .map(|node| graph.neighbours(node).map(|(_, other)| other).collect())
                            .unwrap_or_default();
                        for edge in &graph.edges {
                            let candidate = edge.relation.is_candidate();
                            let touches = focus.is_some_and(|node| edge.from == node || edge.to == node);
                            // Candidates are noise until asked for, except around the focused node.
                            if candidate && !show_candidates && !touches {
                                continue;
                            }
                            if !shown(edge.from) || !shown(edge.to) {
                                continue;
                            }
                            let (Some(start), Some(end)) = (place(edge.from), place(edge.to)) else {
                                continue;
                            };
                            let base = match edge.relation {
                                Relation::Catalog { .. } => palette.text_dim,
                                Relation::Implements => palette.info,
                                Relation::ConfiguredBy => palette.ok,
                                Relation::Candidate { .. } => palette.warn,
                            };
                            let alpha = match (touches, focus.is_some(), candidate) {
                                (true, _, _) => 0.95,
                                (false, true, _) => 0.12,
                                (false, false, true) => 0.25,
                                (false, false, false) => 0.5,
                            };
                            if edge.from == edge.to {
                                paint_dot(start + point(px(0.), px(-9.)), 6., faded(base, alpha * 0.4), window);
                                continue;
                            }
                            paint_line(start, end, if touches { 1.4 } else { 0.7 }, faded(base, alpha), window);
                            if touches && !candidate {
                                let delta = end - start;
                                let length = f32::from(delta.x).hypot(f32::from(delta.y)).max(1.);
                                let tip = end - delta * (9. / length);
                                paint_dot(tip, 2.2, faded(base, 0.95), window);
                            }
                        }
                        let mut targets = Vec::with_capacity(graph.nodes.len());
                        for (index, node) in graph.nodes.iter().enumerate() {
                            if !shown(index) {
                                continue;
                            }
                            let Some(position) = place(index) else {
                                continue;
                            };
                            let focused = focus == Some(index);
                            let near = focused || neighbours.contains(&index);
                            let color = group_color(&groups, &node.group, &palette);
                            let radius = node_radius(node.kind) * if focused { 1.5 } else { 1. };
                            let alpha = if focus.is_some() && !near { 0.25 } else { 1. };
                            if selected == Some(index) {
                                paint_dot(position, radius + 3.5, faded(palette.accent, 0.9), window);
                            }
                            paint_dot(position, radius, faded(color, alpha), window);
                            targets.push((index, position, radius));
                        }
                        *hits.borrow_mut() = targets;
                        // The focused record always gets its name, then its
                        // neighbours, then everything else while room remains.
                        let room_for = |text: &str, size: f32| px(text.chars().count() as f32 * size * LABEL_ADVANCE + 6.);
                        let candidates = focus
                            .into_iter()
                            .chain(label_order.iter().copied().filter(|node| neighbours.contains(node)))
                            .chain(
                                label_order
                                    .iter()
                                    .copied()
                                    .filter(|node| focus.is_none() && !neighbours.contains(node)),
                            );
                        let mut labelled = 0;
                        for index in candidates {
                            if labelled >= LABELS_PER_FRAME {
                                break;
                            }
                            let (Some(node), Some(label), Some(position)) =
                                (graph.nodes.get(index), labels.get(index), place(index))
                            else {
                                continue;
                            };
                            if !shown(index) || !bounds.contains(&position) {
                                continue;
                            }
                            let focused = focus == Some(index);
                            let size = if focused { 12. } else { LABEL_SIZE };
                            let width = room_for(label, size);
                            let reach = px(node_radius(node.kind) + 5.);
                            // On a ring, names grow away from the middle so they
                            // leave the links inside the ring uncovered.
                            let leftward = arrange == Arrange::Rings
                                && positions.get(index).is_some_and(|(x, _)| *x < 0.5);
                            let origin = if leftward {
                                position + point(-reach - width + px(6.), px(-7.))
                            } else {
                                position + point(reach, px(-7.))
                            };
                            let room = Bounds::new(origin, gpui::size(width, px(size * 1.4)));
                            if !focused && claimed.iter().any(|other| other.intersects(&room)) {
                                continue;
                            }
                            claimed.push(room);
                            labelled += 1;
                            paint_text(
                                label,
                                origin,
                                px(size),
                                faded(palette.text, if focus.is_some() { 1. } else { 0.8 }),
                                window,
                                cx,
                            );
                        }
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn toolbar(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let chip = self
            .chosen
            .and_then(|index| self.choices.get(index))
            .map(|chip| format!("{} ({})", chip.part, chip.target))
            .unwrap_or_else(|| "choose one".to_owned());
        let source = match &self.source {
            Some(Source::Bundle { id, .. }) => format!("Bundle {id}"),
            Some(Source::Catalogs) => "Installed catalogs".into(),
            Some(Source::Development) => "Development setup (not verified)".into(),
            None => String::new(),
        };
        let counts = format!(
            "{} nodes · {} relations",
            self.graph.nodes.len(),
            self.graph.edges.len()
        );
        div()
            .flex()
            .items_center()
            .gap(sp(8.))
            .px(sp(10.))
            .py(sp(6.))
            .border_b_1()
            .border_color(palette.border_faint)
            .text_size(sp(11.5))
            .child(
                div()
                    .px(sp(6.))
                    .py(sp(1.))
                    .rounded(sp(3.))
                    .bg(palette.warn_soft)
                    .text_color(palette.warn)
                    .text_size(sp(10.))
                    .child("EXPERIMENTAL"),
            )
            .child(
                Button::new("capability-target")
                    .ghost()
                    .small()
                    .label(format!("Chip: {chip}"))
                    .tooltip("Next chip this workspace uses")
                    .disabled(self.choices.len() < 2)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = this.chosen.map_or(0, |index| (index + 1) % this.choices.len().max(1));
                        if Some(next) != this.chosen {
                            this.chosen = Some(next);
                            this.reload(cx);
                        }
                    })),
            )
            .child(
                Button::new("capability-arrange")
                    .ghost()
                    .small()
                    .label(match self.arrange {
                        Arrange::Rings => "Arrange: Rings",
                        Arrange::Network => "Arrange: Network",
                    })
                    .tooltip("Rings: capabilities in the middle, the software that delivers them around that, hardware outside in one arc per kind. Network: linked records pull together.")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.arrange = match this.arrange {
                            Arrange::Rings => Arrange::Network,
                            Arrange::Network => Arrange::Rings,
                        };
                        this.zoom = 1.;
                        this.pan = Point::default();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("capability-candidates")
                    .ghost()
                    .small()
                    .label("Candidate links")
                    .selected(self.show_candidates)
                    .tooltip("Show which resources each capability role could use. These are not evaluated: the solver decides which are valid for a request.")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_candidates = !this.show_candidates;
                        this.reload(cx);
                    })),
            )
            .child(
                Button::new("capability-fit")
                    .ghost()
                    .small()
                    .icon(IconName::Maximize)
                    .tooltip("Fit the whole graph")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.zoom = 1.;
                        this.pan = Point::default();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("capability-reload")
                    .ghost()
                    .small()
                    .label("Reload")
                    .tooltip("Read the catalog again")
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .child(
                Button::new("capability-bundle")
                    .ghost()
                    .small()
                    .label("Bundle…")
                    .tooltip("Choose the firmware bundle folder")
                    .on_click(cx.listener(|this, _, window, cx| this.choose_bundle(window, cx))),
            )
            .child(div().flex_1())
            .child(div().text_color(palette.text_dim).child(counts))
            .child(div().text_color(palette.text_faint).child(source))
            .into_any_element()
    }

    fn legend(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let groups = self.graph.groups();
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(sp(6.))
            .px(sp(10.))
            .py(sp(5.))
            .text_size(sp(10.5));
        for (index, group) in groups.iter().enumerate() {
            let hidden = self.hidden_groups.contains(group);
            let count = self
                .graph
                .nodes
                .iter()
                .filter(|node| node.group == *group)
                .count();
            let color = group_color(&groups, group, palette);
            let name = group.clone();
            row = row.child(
                div()
                    .id(("capability-group", index))
                    .flex()
                    .items_center()
                    .gap(sp(4.))
                    .px(sp(6.))
                    .py(sp(2.))
                    .rounded(sp(3.))
                    .cursor_pointer()
                    .hover(|style| style.bg(palette.surface_hover))
                    .text_color(if hidden { palette.text_faint } else { palette.text })
                    .child(
                        div()
                            .size(sp(8.))
                            .rounded_full()
                            .bg(if hidden { faded(color, 0.25) } else { color }),
                    )
                    .child(format!("{group} {count}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.hidden_groups.remove(&name) {
                            this.hidden_groups.insert(name.clone());
                        }
                        cx.notify();
                    })),
            );
        }
        row.into_any_element()
    }

    fn details(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut panel = div()
            .id("capability-details")
            .w(sp(320.))
            .h_full()
            .flex_shrink_0()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(palette.border_faint)
            .px(sp(10.))
            .py(sp(8.))
            .flex()
            .flex_col()
            .gap(sp(6.))
            .text_size(sp(11.5));
        let Some((index, node)) = self
            .selected
            .and_then(|index| self.graph.nodes.get(index).map(|node| (index, node)))
        else {
            let mut hint = panel
                .text_color(palette.text_dim)
                .child("Rings read from the middle out. Capabilities: what the firmware can be asked to do. Implementations: the software components that do it. Resources: the chip hardware they use, one arc per kind.")
                .child("Click a record to see what it connects to and walk to its neighbours. Click a hardware record to see every capability that could use it.")
                .child("Scroll to zoom, drag to pan, Shift+scroll to move.");
            for line in &self.qualification {
                hint = hint.child(div().text_color(palette.text_faint).child(line.clone()));
            }
            if !self.graph.dangling.is_empty() {
                hint = hint.child(div().text_color(palette.warn).child(format!(
                    "{} catalog references point outside this target and are not drawn.",
                    self.graph.dangling.len()
                )));
            }
            return hint.into_any_element();
        };
        let heading = |text: &str| {
            div()
                .pt(sp(6.))
                .text_size(sp(10.))
                .text_color(palette.text_faint)
                .child(text.to_uppercase())
        };
        panel = panel
            .child(
                div()
                    .text_size(sp(10.))
                    .text_color(palette.text_faint)
                    .child(format!("{} · {}", node.kind.title(), node.group)),
            )
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(sp(13.))
                    .child(node.id.clone()),
            );
        if !node.summary.is_empty() {
            panel = panel.child(div().text_color(palette.text_dim).child(node.summary.clone()));
        }
        for (title, entries) in [("Attributes", &node.attributes), ("Conditions", &node.conditions)] {
            if entries.is_empty() {
                continue;
            }
            panel = panel.child(heading(title));
            for (key, value) in entries {
                panel = panel.child(
                    div()
                        .flex()
                        .gap(sp(6.))
                        .child(div().text_color(palette.text_dim).child(key.clone()))
                        .child(div().flex_1().child(value.clone())),
                );
            }
        }
        let mut neighbours: Vec<(usize, usize)> = self.graph.neighbours(index).collect();
        neighbours.sort_by_key(|(edge, _)| {
            self.graph
                .edges
                .get(*edge)
                .is_some_and(|record| record.relation.is_candidate())
        });
        if !neighbours.is_empty() {
            panel = panel.child(heading(&format!("Connected ({})", neighbours.len())));
        }
        for (row, (edge_index, other)) in neighbours.into_iter().enumerate() {
            let (Some(edge), Some(neighbour)) =
                (self.graph.edges.get(edge_index), self.graph.nodes.get(other))
            else {
                continue;
            };
            let outgoing = edge.from == index;
            let relation = match &edge.relation {
                Relation::Candidate { parameter_dependent: true, .. } => {
                    format!("{} (depends on request parameters)", edge.relation.label())
                }
                relation => relation.label(),
            };
            let visible = self.visible(other);
            panel = panel.child(
                div()
                    .id(("capability-neighbour", row))
                    .px(sp(6.))
                    .py(sp(3.))
                    .rounded(sp(3.))
                    .cursor_pointer()
                    .hover(|style| style.bg(palette.surface_hover))
                    .child(
                        div()
                            .text_size(sp(10.))
                            .text_color(if edge.relation.is_candidate() {
                                palette.warn
                            } else {
                                palette.text_faint
                            })
                            .child(format!("{} {relation}", if outgoing { "→" } else { "←" })),
                    )
                    .child(
                        div()
                            .text_color(if visible { palette.text } else { palette.text_dim })
                            .child(neighbour.id.clone()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(group) = this.graph.nodes.get(other).map(|node| node.group.clone()) {
                            this.hidden_groups.remove(&group);
                        }
                        this.select(Some(other), cx);
                    })),
            );
        }
        if !node.evidence.is_empty() {
            panel = panel
                .child(heading("Evidence"))
                .child(div().text_color(palette.text_dim).child(node.evidence.join(", ")));
        }
        panel.into_any_element()
    }
}

impl Render for CapabilityGraphView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = current_palette(cx);
        let body = match &self.status {
            Status::Choose => {
                let mut list = div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(sp(8.))
                    .child(div().text_color(palette.text_dim).child("Choose a chip to explore its capabilities."));
                for (index, chip) in self.choices.iter().enumerate() {
                    list = list.child(
                        Button::new(("capability-chip", index))
                            .small()
                            .outline()
                            .label(format!("{} ({})", chip.part, chip.target))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.chosen = Some(index);
                                this.reload(cx);
                            })),
                    );
                }
                list.into_any_element()
            }
            Status::Ready => div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(div().flex_1().min_w_0().child(self.canvas(palette, cx)))
                .child(self.details(&palette, cx))
                .into_any_element(),
            Status::Loading(message) => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(palette.text_dim)
                .child(message.clone())
                .into_any_element(),
            Status::Unavailable(message) => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(sp(10.))
                .px(sp(24.))
                .child(div().text_color(palette.text).child("The capability graph is not available"))
                .child(div().text_color(palette.text_dim).child(message.clone()))
                .child(
                    Button::new("capability-choose-bundle")
                        .small()
                        .outline()
                        .label("Choose firmware bundle folder")
                        .on_click(cx.listener(|this, _, window, cx| this.choose_bundle(window, cx))),
                )
                .child(
                    Button::new("capability-retry")
                        .ghost()
                        .small()
                        .label("Try again")
                        .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                )
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.surface)
            .text_color(palette.text)
            .child(self.toolbar(&palette, cx))
            .when(matches!(self.status, Status::Ready), |this| {
                this.child(self.legend(&palette, cx))
            })
            .child(body)
    }
}
