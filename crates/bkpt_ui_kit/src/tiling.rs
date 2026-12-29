// SPDX-License-Identifier: GPL-3.0-or-later
//! The view layer of the layout model: tile chrome, the drag payload, drop
//! zones and their preview, and split rendering. Callers own the layout, the
//! element ids and what a tile shows.
use crate::{
    divider::{divider_with_selector, gutter_with_gap},
    layout::{DropEdge, Layout, NodePath, SplitAxis},
    theme::{Palette, R_SM, UI_FONT, sp},
};
use gpui::{prelude::*, *};
use std::{cell::{Cell, RefCell}, collections::BTreeMap, rc::Rc};

/// A grip or tab being dragged. `owner` keeps the drag inside the view that
/// started it; the item type keeps one tiling's items out of another's tiles.
pub struct TileDrag<T> {
    pub owner: EntityId,
    pub source: DragSource<T>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragSource<T> {
    Panel(T),
    Tile { id: u64, anchor: T },
}

pub struct DragGhost(pub SharedString);
impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::current_palette(cx);
        div()
            .px(sp(12.))
            .py(sp(6.))
            .bg(p.surface_3)
            .text_color(p.text)
            .text_size(sp(12.))
            .child(self.0.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropTarget {
    Split(DropEdge),
    Group,
}

impl DropTarget {
    /// One intent per pointer position. Normalized distance keeps short/wide panes
    /// usable, and selects the nearest edge at corners instead of overlapping zones.
    pub fn at(bounds: Bounds<Pixels>, pointer: Point<Pixels>) -> Option<Self> {
        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) || !bounds.contains(&pointer)
        {
            return None;
        }
        let x = f32::from(pointer.x - bounds.origin.x) / f32::from(bounds.size.width);
        let y = f32::from(pointer.y - bounds.origin.y) / f32::from(bounds.size.height);
        let horizontal = x.min(1. - x);
        let vertical = y.min(1. - y);
        if horizontal > 0.25 && vertical > 0.25 {
            return Some(Self::Group);
        }
        Some(Self::Split(if vertical <= horizontal {
            if y < 0.5 {
                DropEdge::Top
            } else {
                DropEdge::Bottom
            }
        } else if x < 0.5 {
            DropEdge::Left
        } else {
            DropEdge::Right
        }))
    }

    /// Preview the resulting half-pane split, not the smaller pointer hit region.
    pub fn preview(self, mut bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        match self {
            Self::Split(DropEdge::Top | DropEdge::Bottom) => {
                bounds.size.height /= 2.;
                if self == Self::Split(DropEdge::Bottom) {
                    bounds.origin.y += bounds.size.height;
                }
            }
            Self::Split(DropEdge::Left | DropEdge::Right) => {
                bounds.size.width /= 2.;
                if self == Self::Split(DropEdge::Right) {
                    bounds.origin.x += bounds.size.width;
                }
            }
            Self::Group => {}
        }
        bounds
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Split(DropEdge::Top) => "Dock above",
            Self::Split(DropEdge::Bottom) => "Dock below",
            Self::Split(DropEdge::Left) => "Dock left",
            Self::Split(DropEdge::Right) => "Dock right",
            Self::Group => "Group views",
        }
    }

    pub fn apply<T: Copy + PartialEq + std::fmt::Debug>(
        self,
        layout: &mut Layout<T>,
        source: DragSource<T>,
        tile: u64,
    ) {
        match (source, self) {
            (DragSource::Panel(item), Self::Split(edge)) => layout.split_with(item, tile, edge),
            (DragSource::Panel(item), Self::Group) => layout.move_to_tile(item, tile),
            (DragSource::Tile { id, anchor }, target) => {
                // Restoring a target's layout during a drag can recycle tile IDs.
                if layout.find_tile_of(anchor) == Some(id) {
                    let edge = match target {
                        Self::Split(edge) => Some(edge),
                        Self::Group => None,
                    };
                    layout.move_tile(id, tile, edge);
                }
            }
        }
    }
}

pub fn target_for<T: PartialEq>(
    bounds: Bounds<Pixels>,
    pointer: Point<Pixels>,
    tile: u64,
    items: &[T],
    dragged: DragSource<T>,
) -> Option<DropTarget> {
    let target = DropTarget::at(bounds, pointer)?;
    // Dragging a view back onto itself must not advertise a no-op as a dock target.
    match dragged {
        DragSource::Tile { id, .. } if id == tile => None,
        DragSource::Panel(item)
            if items.contains(&item) && (items.len() == 1 || target == DropTarget::Group) =>
        {
            None
        }
        _ => Some(target),
    }
}

/// Makes `bar` start a tile drag of `source`. `on_start` runs on the owning
/// view when the drag begins, so it can mount its drop overlays.
pub fn draggable<V: 'static, T: Copy + 'static>(
    bar: Stateful<Div>,
    source: DragSource<T>,
    ghost: impl Into<SharedString>,
    cx: &mut Context<V>,
    on_start: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    let owner = cx.entity_id();
    let weak = cx.weak_entity();
    let ghost = ghost.into();
    bar.on_drag(TileDrag { owner, source }, move |_, _, _, cx| {
        if let Err(error) = weak.update(cx, |view, cx| on_start(view, cx)) {
            eprintln!("Could not start a tile drag: {error}");
        }
        let ghost = ghost.clone();
        cx.new(|_| DragGhost(ghost))
    })
}

/// The corner grip: the handle that drags a view, or a whole tab group.
/// The element id is `(name, tile)` and the selector `{name}-{tile}`.
pub fn grip(name: &'static str, tile: u64, grouped: bool, p: &Palette) -> Stateful<Div> {
    div()
        .id((name, tile))
        .debug_selector(move || format!("{name}-{tile}"))
        .h_full()
        .flex()
        .items_center()
        .gap(sp(4.))
        .min_w(sp(if grouped { 24. } else { 30. }))
        .when(grouped, |grip| grip.justify_center())
        .flex_shrink_0()
        .cursor_move()
        .px(sp(4.))
        .child(div().text_color(p.text_faint).child("⠿"))
}

/// A tab in a tab group: the selected one carries the accent edge.
pub fn tab(label: Stateful<Div>, close_button: Stateful<Div>, active: bool, p: &Palette) -> Div {
    let selected = p.well;
    div()
        .flex()
        .items_center()
        .h_full()
        .flex_shrink_0()
        .border_b_2()
        .border_color(if active { p.accent } else { p.border })
        .when(active, |tab| {
            tab.bg(selected).font_weight(FontWeight::SEMIBOLD)
        })
        .child(label.h_full().rounded_none())
        .child(close(close_button))
}

/// The close button's fixed square at the end of a header.
pub fn close(button: Stateful<Div>) -> Stateful<Div> {
    button
        .w(sp(22.))
        .h_full()
        .px_0()
        .justify_center()
        .flex_shrink_0()
}

/// The scroll position of each tile's tab strip. In a narrow tile the tab of
/// the shown item can be outside of the strip, and the tile then looks as if it
/// showed the item whose tab is seen.
pub struct TabStrips<T>(RefCell<BTreeMap<u64, (ScrollHandle, T, usize)>>);

impl<T> Default for TabStrips<T> {
    fn default() -> Self {
        Self(RefCell::default())
    }
}

impl<T: PartialEq> TabStrips<T> {
    /// The strip of `tile`, with the tab at `index` in sight. It also stays there when the
    /// tile gets narrower, but a strip that somebody scrolled away from it is left alone.
    pub fn follow(&self, tile: u64, shown: T, index: usize) -> ScrollHandle {
        let mut strips = self.0.borrow_mut();
        let (scroll, follows) = match strips.remove(&tile) {
            Some((scroll, last, at)) => {
                let follows = last != shown || is_in_sight(&scroll, at);
                (scroll, follows)
            }
            None => (ScrollHandle::new(), true),
        };
        if follows {
            scroll.scroll_to_item(index);
        }
        strips.insert(tile, (scroll.clone(), shown, index));
        scroll
    }
}

fn is_in_sight(scroll: &ScrollHandle, index: usize) -> bool {
    let Some(tab) = scroll.bounds_for_item(index) else {
        return true;
    };
    let (strip, offset, rounding) = (scroll.bounds(), scroll.offset().x, px(1.));
    let (left, right) = (tab.left() + offset, tab.right() + offset);
    left >= strip.left() - rounding && (right <= strip.right() + rounding || left <= strip.left() + rounding)
}

/// Element names of one tiling's chrome; each element id is `(name, tile)`.
#[derive(Clone, Copy)]
pub struct ChromeNames {
    pub header: &'static str,
    pub tabs: &'static str,
    pub frame: &'static str,
    pub body: &'static str,
}

/// A tile: a 28 px header (grip, then the tab strip or the caller's
/// controls, then trailing controls such as close), an optional row under
/// it, the body and at most two overlays. Header children go into the
/// header as they are given, so building a tile allocates no lists.
pub struct TileChrome {
    tile: u64,
    names: ChromeNames,
    header: Stateful<Div>,
    under_header: Option<AnyElement>,
    body: AnyElement,
    overlays: [Option<AnyElement>; 2],
    radius: Pixels,
    bordered: bool,
}

impl TileChrome {
    pub fn new(
        tile: u64,
        names: ChromeNames,
        grip: impl IntoElement,
        body: impl IntoElement,
        p: &Palette,
    ) -> Self {
        let header = div()
            .id((names.header, tile))
            .relative()
            .h(sp(28.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .text_size(sp(11.5))
            .bg(p.surface_2)
            .border_b_1()
            .border_color(p.border)
            .child(grip);
        Self {
            tile,
            names,
            header,
            under_header: None,
            body: body.into_any_element(),
            overlays: [None, None],
            radius: px(0.),
            bordered: true,
        }
    }

    /// The tab group's tabs, in a strip that scrolls sideways.
    pub fn tabs(mut self, scroll: &ScrollHandle, tabs: impl IntoIterator<Item = impl IntoElement>) -> Self {
        self.header = self.header.child(
            div()
                .id((self.names.tabs, self.tile))
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .overflow_x_scroll()
                .track_scroll(scroll)
                .children(tabs),
        );
        self
    }

    /// Controls shown after the grip, in place of a tab strip.
    pub fn controls(mut self, controls: impl IntoElement) -> Self {
        self.header = self.header.child(controls);
        self
    }

    pub fn trailing(mut self, element: impl IntoElement) -> Self {
        self.header = self.header.child(element);
        self
    }

    pub fn under_header(mut self, row: Option<AnyElement>) -> Self {
        self.under_header = row;
        self
    }

    /// Covers the tile. The first overlay given is painted below the
    /// second; a third replaces the second.
    pub fn overlay(mut self, overlay: Option<AnyElement>) -> Self {
        if let Some(overlay) = overlay {
            match &mut self.overlays {
                [first @ None, _] => *first = Some(overlay),
                [_, second] => *second = Some(overlay),
            }
        }
        self
    }

    pub fn radius(mut self, radius: Pixels) -> Self {
        self.radius = radius;
        self
    }

    /// Flush tiles separated by dividers draw no border of their own.
    pub fn bordered(mut self, bordered: bool) -> Self {
        self.bordered = bordered;
        self
    }

    pub fn render(self, p: &Palette) -> Stateful<Div> {
        let [first, second] = self.overlays;
        let body = div()
            .id((self.names.body, self.tile))
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .child(self.body);
        div()
            .id((self.names.frame, self.tile))
            .relative()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(p.well)
            .rounded(self.radius)
            .when(self.bordered, |frame| {
                frame.border_1().border_color(p.border)
            })
            .overflow_hidden()
            .child(self.header)
            .children(self.under_header)
            .child(body)
            .children(first)
            .children(second)
    }
}

/// Covers a tile while a drag of the same owner runs, paints where the drop
/// would land and reports the drop. The target is resolved from the release
/// position; `on_drop` gets `None` when the release is no target.
pub fn drop_overlay<V: 'static, T: Copy + PartialEq + 'static>(
    id: impl Into<ElementId>,
    selector: Option<String>,
    tile: u64,
    items: Vec<T>,
    p: &Palette,
    cx: &mut Context<V>,
    on_drop: impl Fn(&mut V, Option<DropTarget>, DragSource<T>, &mut Context<V>) + 'static,
) -> AnyElement {
    let owner = cx.entity_id();
    let p = *p;
    let items: Rc<[T]> = items.into();
    let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
    let hovered = Rc::new(Cell::new(None::<DragSource<T>>));
    let painted = Rc::new(Cell::new(None::<DropTarget>));
    let hover_drag = hovered.clone();
    let move_items = items.clone();
    let move_painted = painted.clone();
    let drop_bounds = bounds.clone();
    let drop_items = items.clone();
    div()
        .id(id)
        .when_some(selector, |overlay, selector| {
            overlay.debug_selector(move || selector)
        })
        .absolute()
        .inset_0()
        .occlude()
        .can_drop(move |drag, _, _| {
            drag.downcast_ref::<TileDrag<T>>()
                .is_some_and(|drag| drag.owner == owner)
        })
        .drag_over::<TileDrag<T>>(move |style, drag, _, _| {
            hover_drag.set(Some(drag.source));
            style
        })
        .on_drag_move(move |event: &DragMoveEvent<TileDrag<T>>, window, cx| {
            if event.drag(cx).owner != owner {
                return;
            }
            let target = target_for(
                event.bounds,
                event.event.position,
                tile,
                &move_items,
                event.drag(cx).source,
            );
            if target != move_painted.get() {
                window.refresh();
            }
        })
        .on_drop(cx.listener(move |view, drag: &TileDrag<T>, window, cx| {
            if drag.owner != owner {
                return;
            }
            // Resolve from the release position, never a cached hover from another pane.
            let target = target_for(
                drop_bounds.get(),
                window.mouse_position(),
                tile,
                &drop_items,
                drag.source,
            );
            on_drop(view, target, drag.source, cx);
            cx.stop_propagation();
            cx.notify();
        }))
        .child(
            canvas(
                move |area, _, _| bounds.set(area),
                move |area, _, window, cx| {
                    let target = hovered.get().and_then(|drag| {
                        target_for(area, window.mouse_position(), tile, &items, drag)
                    });
                    painted.set(target);
                    let Some(target) = target else { return };
                    let preview = target.preview(area);
                    window.paint_quad(
                        fill(preview, p.accent_soft)
                            .border_widths(px(1.))
                            .border_color(p.accent_line)
                            .corner_radii(sp(R_SM)),
                    );
                    let label = target.label();
                    let line = window.text_system().shape_line(
                        label.into(),
                        sp(11.5),
                        &[TextRun {
                            len: label.len(),
                            font: font(UI_FONT),
                            color: p.text.into(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        }],
                        None,
                    );
                    let line_height = sp(20.);
                    if preview.size.width >= line.width + sp(16.)
                        && preview.size.height >= line_height + sp(8.)
                    {
                        let origin = point(
                            preview.origin.x + (preview.size.width - line.width) / 2.,
                            preview.origin.y + (preview.size.height - line_height) / 2.,
                        );
                        window.paint_quad(
                            fill(
                                Bounds::new(
                                    origin - point(sp(4.), px(0.)),
                                    size(line.width + sp(8.), line_height),
                                ),
                                p.surface_2,
                            )
                            .corner_radii(sp(R_SM)),
                        );
                        if let Err(error) =
                            line.paint(origin, line_height, gpui::TextAlign::Left, None, window, cx)
                        {
                            eprintln!("Could not paint the drop label: {error}");
                        }
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}

/// The payload of a split boundary being dragged.
pub struct Resize {
    pub owner: EntityId,
    pub path: NodePath,
    pub index: usize,
}

/// A split of `count` children, sized by `weights`, with a resize handle
/// between each pair. `child` renders the child at an index. `gap: None`
/// draws a flush 1 px divider, `Some` a gutter of that width. Ids are
/// `{name}-split-{path:?}` and `{name}-handle-{path:?}-{index}`; with
/// `selectors` they are also registered as automation selectors.
pub fn split<V: 'static>(
    name: &str,
    path: &NodePath,
    axis: SplitAxis,
    weights: &[f32],
    count: usize,
    gap: Option<Pixels>,
    selectors: bool,
    palette: &Palette,
    cx: &mut Context<V>,
    mut child: impl FnMut(usize, &mut Context<V>) -> AnyElement,
    on_ratio: impl Fn(&mut V, &NodePath, usize, f32, &mut Context<V>) + 'static,
) -> AnyElement {
    let horizontal = axis == SplitAxis::Horizontal;
    let owner = cx.entity_id();
    let drag_path = path.clone();
    let split_id = SharedString::from(format!("{name}-split-{path:?}"));
    let mut split = div()
        .id(split_id.clone())
        .when(selectors, |element| {
            element.debug_selector(|| split_id.to_string())
        })
        .flex_1()
        .size_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .when(!horizontal, |element| element.flex_col())
        .on_drag_move(
            cx.listener(move |view, event: &DragMoveEvent<Resize>, _, cx| {
                let drag = event.drag(cx);
                if drag.owner != owner || drag.path != drag_path {
                    return;
                }
                let value = if horizontal {
                    f32::from(event.event.position.x - event.bounds.origin.x)
                        / f32::from(event.bounds.size.width).max(1.0)
                } else {
                    f32::from(event.event.position.y - event.bounds.origin.y)
                        / f32::from(event.bounds.size.height).max(1.0)
                };
                let index = drag.index;
                on_ratio(view, &drag_path, index, value, cx);
            }),
        );
    for index in 0..count {
        let last = index + 1 == count;
        let weight = weights.get(index).copied().unwrap_or(1.0 / count as f32);
        split = split.child(
            div()
                .flex()
                .min_w_0()
                .min_h_0()
                .when(last, |element| element.flex_1())
                .when(!last && horizontal, |element| {
                    element.w(relative(weight)).h_full()
                })
                .when(!last && !horizontal, |element| {
                    element.h(relative(weight)).w_full()
                })
                .child(child(index, cx)),
        );
        if !last {
            let handle = SharedString::from(format!("{name}-handle-{path:?}-{index}"));
            let selector = selectors.then(|| handle.to_string());
            let payload = Resize {
                owner,
                path: path.clone(),
                index,
            };
            split = split.child(match gap {
                Some(gap) => gutter_with_gap(handle, horizontal, payload, palette, gap),
                None => divider_with_selector(handle, selector, horizontal, payload, palette),
            });
        }
    }
    split.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{DragSource, DropTarget, target_for};
    use crate::layout::{DropEdge, Layout, LayoutNode, SplitAxis};
    use gpui::{Bounds, point, px, size};

    #[test]
    fn drop_targets_apply_to_any_item_type() {
        let area = Bounds::new(point(px(0.), px(0.)), size(px(400.), px(200.)));
        let centre = point(px(200.), px(100.));
        let right = point(px(399.), px(100.));
        let mut layout: Layout<u32> = Layout::empty();
        layout.append(1, SplitAxis::Horizontal);
        layout.append(2, SplitAxis::Horizontal);
        let first = layout.find_tile_of(1).unwrap_or_default();
        let second = layout.find_tile_of(2).unwrap_or_default();

        assert_eq!(
            target_for(area, centre, first, &[1u32], DragSource::Panel(1)),
            None
        );
        assert_eq!(
            target_for(area, right, first, &[1u32], DragSource::Panel(1)),
            None
        );
        assert_eq!(
            target_for(
                area,
                centre,
                first,
                &[1u32],
                DragSource::Tile {
                    id: first,
                    anchor: 1
                }
            ),
            None
        );

        let centre_target = target_for(area, centre, second, &[2u32], DragSource::Panel(1));
        assert_eq!(centre_target, Some(DropTarget::Group));
        DropTarget::Group.apply(&mut layout, DragSource::Panel(1), second);
        assert!(
            matches!(layout.root(), Some(LayoutNode::Tile { panels, active: 1, .. }) if panels == &[2, 1])
        );

        let edge_target = target_for(area, right, second, &[2u32, 1], DragSource::Panel(1));
        assert_eq!(edge_target, Some(DropTarget::Split(DropEdge::Right)));
        DropTarget::Split(DropEdge::Right).apply(&mut layout, DragSource::Panel(1), second);
        assert_eq!(layout.tile_count(), 2);
        assert_eq!(layout.open_panels(), vec![2, 1]);
        assert!(matches!(
            layout.root(),
            Some(LayoutNode::Split {
                axis: SplitAxis::Horizontal,
                ..
            })
        ));
    }
}
