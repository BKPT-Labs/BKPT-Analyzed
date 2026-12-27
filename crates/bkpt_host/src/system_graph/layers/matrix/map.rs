// SPDX-License-Identifier: GPL-3.0-or-later
use super::super::super::{
    SystemGraphView,
    chat_panel::{ContextChip, ShapeKey, ShapeKind, Shapes},
    context_map::{self, LABEL_SIZE, MapKind, MapLayout, Placed, RING_RADII},
    context_panel::{Panel, Row},
};
use super::blocks;
use crate::{
    code_impact_graph::{paint_dot, paint_text},
    radial::{faded, hit_test, paint_line, zoomed},
};
use gpui::{prelude::*, *};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use va_gpui_kit::theme::{Palette, current_palette, sp};

const LIST_ROW: f32 = 24.;

/// The Map mode's view state. It is session state, like the picture's.
pub(super) struct State {
    zoom: f32,
    pan: Point<Pixels>,
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
    hovered: Option<usize>,
    selected: Option<usize>,
    /// The module a double click centred the map on.
    pub(super) center_on: Option<String>,
    /// The map the hover and the selection belong to.
    layout: Option<std::rc::Weak<MapLayout>>,
    /// The selected node's facts, kept while it stays selected.
    facts: Option<(usize, Rc<[Row]>)>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    hits: Rc<RefCell<Vec<(usize, Point<Pixels>, f32)>>>,
    list: UniformListScrollHandle,
}

impl Default for State {
    fn default() -> Self {
        Self {
            zoom: 1.,
            pan: Point::default(),
            drag: None,
            hovered: None,
            selected: None,
            center_on: None,
            layout: None,
            facts: None,
            bounds: Rc::default(),
            hits: Rc::default(),
            list: UniformListScrollHandle::new(),
        }
    }
}

impl State {
    /// At the fitted size and centred.
    pub(super) fn fitted(&self) -> bool {
        self.zoom == 1. && self.pan == Point::default()
    }

    /// Back to the fitted size, centred.
    pub(super) fn fit(&mut self) {
        self.zoom = 1.;
        self.pan = Point::default();
    }

    /// Scrolls the side list to a row of the module's context.
    pub(super) fn scroll_list_to(&self, row: usize) {
        self.list.scroll_to_item(row, ScrollStrategy::Top);
    }
}

/// What the picture has picked, as the map's subject needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Picked<'a> {
    Nothing,
    Module { id: &'a str, group: bool },
    /// Several things, or a wire or net: the map has no one module.
    Other,
}

/// The module the map is about: the one a double click centred it on in
/// this layer, else the module picked in the open layer, else the open
/// layer itself. It follows navigation and picks at once; a group the
/// engineer made has no map.
pub(super) fn subject(layer: &str, layer_is_group: bool, picked: Picked, centred: Option<&str>) -> Option<String> {
    if let Some(centred) = centred {
        return Some(centred.to_owned());
    }
    match picked {
        Picked::Module { id, group: false } => Some(id.to_owned()),
        Picked::Module { group: true, .. } | Picked::Other => None,
        Picked::Nothing => (!layer_is_group).then(|| layer.to_owned()),
    }
}

fn kind_color(kind: MapKind, p: &Palette) -> Rgba {
    match kind {
        MapKind::Module => p.accent,
        MapKind::Part => p.syn_fn,
        MapKind::Peer | MapKind::Inside => p.info,
        MapKind::Firmware => p.syn_kw,
        MapKind::Code | MapKind::Proposed | MapKind::Use => p.ok,
        MapKind::Document => p.syn_type,
        MapKind::TestPoint | MapKind::Channel => p.warn,
        MapKind::More => p.text_dim,
    }
}

/// The map placed in `bounds`, in window coordinates.
fn placed(layout: &MapLayout, bounds: Bounds<Pixels>, zoom: f32, pan: Point<Pixels>) -> Vec<Placed> {
    let origin = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    let mut placed = context_map::geometry(
        layout,
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
        zoom,
        (f32::from(pan.x), f32::from(pan.y)),
    );
    for node in &mut placed {
        node.x += origin.0;
        node.y += origin.1;
        for area in node.label.iter_mut().chain(std::iter::once(&mut node.focus_label)) {
            area.x += origin.0;
            area.y += origin.1;
        }
    }
    placed
}

/// A circle of radius `reach` round `center`: a ring of the map, or the
/// outline of a node.
fn paint_ring(center: Point<Pixels>, reach: f32, color: Rgba, window: &mut Window) {
    let mut path = PathBuilder::stroke(px(0.8));
    for step in 0..=96 {
        let turn = step as f32 / 96. * std::f32::consts::TAU;
        let at = center + point(px(reach * turn.sin()), px(-reach * turn.cos()));
        if step == 0 {
            path.move_to(at);
        } else {
            path.line_to(at);
        }
    }
    if let Some(path) = util::ResultExt::log_err(path.build()) {
        window.paint_path(path, color);
    }
}

fn paint_dashed(start: Point<Pixels>, end: Point<Pixels>, width: f32, color: Rgba, window: &mut Window) {
    let delta = end - start;
    let length = f32::from(delta.x).hypot(f32::from(delta.y));
    let dashes = (length / 8.).floor() as usize;
    for dash in (0..dashes).step_by(2) {
        let from = start + delta * (dash as f32 / dashes as f32);
        let to = start + delta * ((dash + 1) as f32 / dashes as f32);
        paint_line(from, to, width, color, window);
    }
}

fn map_view(view: &mut SystemGraphView) -> &mut State {
    &mut view.layer_canvas.matrix.map
}

/// The node a pointer is over, from the last frame's targets.
fn hit(view: &SystemGraphView, position: Point<Pixels>) -> Option<usize> {
    hit_test(&view.layer_canvas.matrix.map.hits.borrow(), position)
}

fn double_click(
    view: &mut SystemGraphView,
    layout: &MapLayout,
    node: usize,
    window: &mut Window,
    cx: &mut Context<SystemGraphView>,
) {
    let Some(found) = layout.nodes.get(node) else {
        return;
    };
    if let Some(target) = found.open.clone() {
        view.open_context_file(target, window, cx);
    } else if let Some(instance) = found.center_on.clone() {
        let state = map_view(view);
        state.center_on = Some(instance);
        state.selected = None;
        state.hovered = None;
        state.pan = Point::default();
        cx.notify();
    }
}

fn canvas_element(
    layout: Rc<MapLayout>,
    state: &State,
    center_instance: String,
    shapes: Rc<Shapes>,
    pending: Rc<std::collections::HashSet<String>>,
    changed: Rc<std::collections::HashSet<String>>,
    p: Palette,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let owner = cx.entity_id();
    let bounds = state.bounds.clone();
    let hits = state.hits.clone();
    let (pan, zoom) = (state.pan, state.zoom);
    let (hovered, selected) = (state.hovered, state.selected);
    let painted = layout.clone();
    let clicked = layout.clone();
    let shown_bounds = bounds.get();
    // Real elements at each node, so automation can find and click one. They
    // follow the last painted size; a new size redraws once to move them.
    let targets: Vec<AnyElement> = if shown_bounds.size.width > px(0.) {
        placed(&layout, shown_bounds, zoom, pan)
            .iter()
            .enumerate()
            .map(|(index, node)| {
                let radius = px(node.radius + 2.);
                div()
                    .id(("system-map-node", index))
                    .debug_selector(move || format!("system-map-node-{index}"))
                    .absolute()
                    .left(px(node.x) - shown_bounds.origin.x - radius)
                    .top(px(node.y) - shown_bounds.origin.y - radius)
                    .size(radius * 2.)
                    .into_any_element()
            })
            .collect()
    } else {
        Vec::new()
    };
    div()
        .id("system-map-canvas")
        .debug_selector(|| "system-map-canvas".into())
        .relative()
        .flex_1()
        .min_w_0()
        .min_h(sp(195.))
        .overflow_hidden()
        .bg(p.well)
        .cursor_crosshair()
        .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
            let delta = event.delta.pixel_delta(px(20.));
            let turned = super::wheel_sensitivity(cx).zoomed_by(f32::from(delta.y));
            let state = map_view(this);
            if event.modifiers.shift {
                state.pan += delta;
            } else {
                (state.zoom, state.pan) = zoomed(
                    state.zoom,
                    state.pan,
                    (turned * 0.003).exp(),
                    event.position,
                    state.bounds.get().center(),
                );
            }
            cx.stop_propagation();
            cx.notify();
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                if event.click_count >= 2 {
                    if let Some(node) = hit(this, event.position) {
                        double_click(this, &clicked, node, window, cx);
                    }
                    return;
                }
                let state = map_view(this);
                state.drag = Some((event.position, state.pan));
            }),
        )
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
            let over = hit(this, event.position);
            let state = map_view(this);
            if let Some((start, pan)) = state.drag {
                state.pan = pan + event.position - start;
                cx.notify();
            } else if over != state.hovered {
                state.hovered = over;
                cx.notify();
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, event: &MouseUpEvent, _, cx| {
                let over = hit(this, event.position);
                let state = map_view(this);
                if let Some((start, _)) = state.drag.take() {
                    let delta = event.position - start;
                    if f32::from(delta.x).abs() + f32::from(delta.y).abs() < 5. {
                        state.selected = over;
                        state.facts = None;
                        state.list = UniformListScrollHandle::new();
                    }
                }
                cx.notify();
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                map_view(this).drag = None;
                cx.notify();
            }),
        )
        .child(
            canvas(
                move |value, _, cx| {
                    if bounds.get() != value {
                        bounds.set(value);
                        // Draw the view again so the node targets follow.
                        cx.notify(owner);
                    }
                },
                move |bounds, _, window, cx| {
                    let layout = &painted;
                    let nodes = placed(layout, bounds, zoom, pan);
                    let Some(center) = nodes.first().map(|node| point(px(node.x), px(node.y))) else {
                        return;
                    };
                    let unit = context_map::scale(f32::from(bounds.size.width), f32::from(bounds.size.height), zoom);
                    for ring in RING_RADII.iter().skip(1) {
                        paint_ring(center, unit * ring, faded(p.text_dim, 0.2), window);
                    }
                    let focus = hovered.or(selected);
                    let near = focus.map(|node| layout.neighbours(node));
                    let lit = |node: usize| near.as_ref().is_none_or(|near| near.contains(&node));
                    let at = |node: usize| nodes.get(node).map(|found| point(px(found.x), px(found.y)));
                    for (from, to) in layout.edges() {
                        let (Some(start), Some(end), Some(node)) = (at(from), at(to), layout.nodes.get(to)) else {
                            continue;
                        };
                        let both = lit(from) && lit(to);
                        let alpha = match (focus.is_some(), both) {
                            (true, true) => 0.9,
                            (true, false) => 0.08,
                            (false, _) => 0.4,
                        };
                        let color = if node.blocked {
                            faded(p.err, alpha)
                        } else {
                            faded(kind_color(node.kind, &p), alpha)
                        };
                        let width = if focus.is_some() && both { 1.4 } else { 0.8 };
                        if node.dashed || node.blocked {
                            paint_dashed(start, end, width, color, window);
                        } else {
                            paint_line(start, end, width, color, window);
                        }
                    }
                    let mut targets = Vec::with_capacity(nodes.len());
                    for (index, (spot, node)) in nodes.iter().zip(&layout.nodes).enumerate() {
                        let position = point(px(spot.x), px(spot.y));
                        let radius = spot.radius * if focus == Some(index) { 1.4 } else { 1. };
                        let alpha = if lit(index) { 1. } else { 0.25 };
                        let module = node.center_on.as_deref().or((index == 0).then_some(center_instance.as_str()));
                        let has_change = node.open.is_none() && module.is_some_and(|id| changed.contains(id));
                        if selected == Some(index) {
                            paint_dot(position, radius + 3.5, faded(p.accent, 0.9), window);
                        }
                        let color = if node.blocked { p.err } else { kind_color(node.kind, &p) };
                        if node.dashed || node.blocked {
                            paint_dot(position, radius, faded(color, 0.35 * alpha), window);
                            paint_ring(position, radius, faded(color, alpha), window);
                        } else {
                            paint_dot(position, radius, faded(color, alpha), window);
                        }
                        targets.push((index, position, radius));
                        if has_change && !node.blocked {
                            paint_dot(position, radius, faded(super::changed_fill(p, selected == Some(index)), alpha), window);
                            paint_ring(position, radius, faded(p.warn, alpha), window);
                        }
                        if node.open.is_none() && module.is_some_and(|module| pending.contains(module)) {
                            let offset = radius * 0.75;
                            paint_dot(position + point(px(offset), px(-offset)), 3.5, p.warn, window);
                        }
                        let key = match (&node.open, &node.center_on) {
                            (Some(target), _) => Some(ShapeKey::File(target.path.clone())),
                            (None, Some(instance)) => Some(ShapeKey::Module(instance.clone())),
                            (None, None) if index == 0 => Some(ShapeKey::Module(center_instance.clone())),
                            (None, None) => None,
                        };
                        if let Some(key) = key {
                            shapes.record(
                                key,
                                ShapeKind::Circle { center: position, radius: px(radius) },
                                bounds,
                            );
                        }
                    }
                    *hits.borrow_mut() = targets;
                    for (index, spot) in nodes.iter().enumerate() {
                        // A label with no free place is drawn only while its
                        // node is focused.
                        let area = match (spot.label, focus == Some(index)) {
                            (_, true) => spot.focus_label,
                            (Some(area), false) => area,
                            (None, false) => continue,
                        };
                        let alpha = if lit(index) { 0.95 } else { 0.35 };
                        paint_text(
                            &spot.text,
                            point(px(area.x + 3.), px(area.y)),
                            px(LABEL_SIZE),
                            faded(p.text, alpha),
                            window,
                            cx,
                        );
                    }
                    if layout.capped {
                        paint_text(
                            &format!(
                                "Up to {} per group and {} under each item are drawn; the +N nodes hold the rest.",
                                context_map::PER_GROUP,
                                context_map::PER_ITEM
                            ),
                            bounds.origin + point(px(8.), px(6.)),
                            px(10.),
                            faded(p.text_dim, 0.9),
                            window,
                            cx,
                        );
                    }
                },
            )
            .absolute()
            .size_full(),
        )
        .children(targets)
        .into_any_element()
}

fn empty(text: SharedString, caption: AnyElement, p: Palette) -> AnyElement {
    div()
        .id("system-map-empty")
        .debug_selector(|| "system-map-empty".into())
        .flex_1()
        .min_h(sp(195.))
        .flex()
        .flex_col()
        .bg(p.well)
        .child(caption)
        .child(div().p(sp(12.)).text_size(sp(12.)).text_color(p.text_dim).child(text))
        .into_any_element()
}

/// The selected node of the map as a chip for the chat: a module or its
/// peer, else the item it shows inside the module in context. The map
/// selects one node at a time.
pub(super) fn selection(
    view: &SystemGraphView,
    panel: Option<&Panel>,
    name: &dyn Fn(&str) -> String,
) -> Vec<ContextChip> {
    let Some(panel) = panel else {
        return Vec::new();
    };
    let owner = (panel.instance.clone(), name(&panel.instance));
    let state = &view.layer_canvas.matrix.map;
    let layout = state.layout.as_ref().and_then(std::rc::Weak::upgrade);
    let node = state
        .selected
        .and_then(|index| Some((index, layout.as_ref()?.nodes.get(index)?.clone())));
    let chip = match node {
        None | Some((0, _)) => ContextChip::module(owner.0, owner.1),
        Some((_, node)) => match (&node.center_on, node.kind) {
            (Some(instance), MapKind::Peer) => ContextChip::pair(owner, (instance.clone(), name(instance)), None),
            (Some(instance), _) => ContextChip::module(instance.clone(), name(instance)),
            (None, MapKind::More) => ContextChip::module(owner.0, owner.1),
            (None, _) => ContextChip::item(owner.0, owner.1, node.label.clone()),
        },
    };
    vec![chip]
}

/// The map of the module in context and, beside it, the facts of the
/// selected node with the same controls as the detail list.
pub(super) fn render(
    view: &mut SystemGraphView,
    panel: Option<Panel>,
    caption: AnyElement,
    why_empty: &'static str,
    stacked: bool,
    side: Pixels,
    detail_hidden: bool,
    pending: Rc<std::collections::HashSet<String>>,
    cx: &mut Context<SystemGraphView>,
) -> AnyElement {
    let p = current_palette(cx);
    let Some(panel) = panel else {
        return empty(why_empty.into(), caption, p);
    };
    let Some(layout) = panel.map.clone() else {
        // Loading, or a design that is not read with its files: the same
        // one line the detail list shows.
        let line = panel.rows.first().map(|row| row.name.clone()).unwrap_or_default();
        return empty(line, caption, p);
    };
    let shapes = view.shapes.clone();
    let changed = view.changes.marks.clone();
    let state = map_view(view);
    if state.layout.as_ref().is_none_or(|shown| shown.as_ptr() != Rc::as_ptr(&layout)) {
        state.layout = Some(Rc::downgrade(&layout));
        state.hovered = None;
        state.selected = None;
        state.facts = None;
    }
    let selected = state.selected.and_then(|index| Some((index, layout.nodes.get(index)?)));
    let rows: Rc<[Row]> = match (selected, &state.facts) {
        (Some((index, _)), Some((kept, rows))) if *kept == index => rows.clone(),
        (Some((index, node)), _) => {
            let rows: Rc<[Row]> = node.facts.clone().into();
            state.facts = Some((index, rows.clone()));
            rows
        }
        (None, _) => panel.rows.clone(),
    };
    let center = layout.nodes.first().map(|node| node.label.clone()).unwrap_or_default();
    let sub: SharedString = match selected {
        Some((_, node)) => format!("{}{}", node.kind.prefix(), node.label).into(),
        None => "Hover a node to see what it touches. Click to select it, double click a file to open it or a module to centre on it."
            .into(),
    };
    let review_id = match selected { Some((0,_)) | None => Some(panel.instance.clone()), Some((_,node)) => node.center_on.clone() };
    let selected_facts = selected.is_some();
    let list_scroll = state.list.clone();
    let canvas = canvas_element(layout, state, panel.instance.clone(), shapes, pending, changed, p, cx);
    let rows = if selected_facts && let Some(id)=review_id.as_deref() {
        let mut facts=view.change_rows(id);
        if facts.is_empty() {rows} else { facts.extend(rows.iter().cloned()); facts.into() }
    } else { rows };
    let heading = blocks::heading("system-map", "Map".into(), center.into(), sub, p)
        .children(review_id.as_deref().and_then(|id|view.change_controls(id,cx)))
        .child(blocks::context_controls(&panel, p, view.view_radius, cx));
    let listed = rows.clone();
    let list = uniform_list(
        "system-map-rows",
        rows.len(),
        cx.processor(move |this: &mut SystemGraphView, range: std::ops::Range<usize>, _, cx| {
            this.note_map_pane(&listed, range.clone());
            let p = current_palette(cx);
            range
                .filter_map(|index| Some(blocks::context_line(index, listed.get(index)?, &this.shapes, this.view_radius, p, cx)))
                .collect::<Vec<_>>()
        }),
    )
    .track_scroll(&list_scroll)
    .size_full();
    let side_pane = div()
        .id("system-map-detail")
        .debug_selector(|| "system-map-detail".into())
        .flex()
        .flex_col()
        .min_h_0()
        .bg(p.surface)
        .border_color(p.border_faint)
        .when(stacked, |pane| pane.w_full().h(sp(LIST_ROW * 10.)).border_t_1())
        .when(!stacked, |pane| pane.w(side).h_full().border_l_1())
        .child(heading)
        .child(
            div()
                .id("system-map-rows-area")
                .debug_selector(|| "system-map-rows".into())
                .flex_1()
                .min_h_0()
                .child(list),
        );
    div()
        .id("system-map-view")
        .debug_selector(|| "system-map-view".into())
        .w_full()
        .min_w_0()
        .min_h(sp(260.))
        .flex_1()
        .flex()
        .when(stacked, |row| row.flex_col())
        .border_t_1()
        .border_b_1()
        .border_color(p.border)
        .overflow_hidden()
        .child(div().flex_1().min_w_0().min_h_0().flex().flex_col().bg(p.well).child(caption).child(canvas))
        .when(!detail_hidden, |row| row.child(side_pane))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Picked, subject};

    #[test]
    fn the_map_follows_the_open_layer_and_the_picked_module() {
        assert_eq!(subject("root/controller", false, Picked::Nothing, None).as_deref(), Some("root/controller"));
        assert_eq!(
            subject("root/panel", false, Picked::Nothing, None).as_deref(),
            Some("root/panel"),
            "another layer is mapped at once, with no picture worked out first"
        );
        assert_eq!(
            subject("root/controller", false, Picked::Module { id: "root/controller/mcu", group: false }, None).as_deref(),
            Some("root/controller/mcu")
        );
        assert_eq!(subject("root/controller", false, Picked::Module { id: "~power", group: true }, None), None);
        assert_eq!(subject("root/controller", false, Picked::Other, None), None);
        assert_eq!(subject("~power", true, Picked::Nothing, None), None, "a group of the view has no map");
        assert_eq!(
            subject("root/controller", false, Picked::Module { id: "root/controller/mcu", group: false }, Some("root/panel"))
                .as_deref(),
            Some("root/panel"),
            "a double click in this layer's map centres it"
        );
    }
}
