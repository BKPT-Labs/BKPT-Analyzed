// SPDX-License-Identifier: GPL-3.0-or-later
//! Contiguous functional pane chrome; the hosted editor keeps its document tabs.
use crate::{workspace::button, DebugWorkspace, PanelInstance, PanelKind};
use gpui::{prelude::*, *};
use gpui_component::tooltip::Tooltip;
use va_gpui_kit::{
    theme::{sp, Palette},
    tiling::{self, ChromeNames, DragSource, TileChrome},
};

const CHROME: ChromeNames = ChromeNames {
    header: "debug-title",
    tabs: "debug-tabs",
    frame: "debug-tile",
    body: "debug-body",
};

impl DebugWorkspace {
    fn draggable(
        &self,
        bar: Stateful<Div>,
        source: DragSource<PanelInstance>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ghost = match source {
            DragSource::Panel(panel) => panel.kind.title(),
            DragSource::Tile { .. } => "Tab group",
        };
        tiling::draggable(bar, source, ghost, cx, |this, cx| {
            this.panel_dragging = true;
            cx.notify();
        })
    }

    pub(crate) fn tile(
        &self,
        id: u64,
        panels: &[PanelInstance],
        active: usize,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = panels
            .get(active)
            .copied()
            .unwrap_or(PanelKind::Source.primary());
        let kind = panel.kind;
        let grouped = panels.len() > 1;
        let source = if grouped {
            DragSource::Tile { id, anchor: panel }
        } else {
            DragSource::Panel(panel)
        };
        let grip = self.draggable(
            tiling::grip("debug-grip", id, grouped, p)
                .when(grouped, |d| d.tooltip(|window, cx| {
                    Tooltip::new("Drag tab group").build(window, cx)
                }))
                .when(!grouped, |d| d
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(self.panel_title(kind)))
                    .child(self.agent_view_highlight(kind))),
            source,
            cx,
        );
        let view = AnyView::from(self.panel_body(panel, cx));
        // A dirty cached ancestor forces every descendant to refresh. These
        // bodies contain independently cached content that must survive snapshots.
        let content = if matches!(kind, PanelKind::Traces | PanelKind::ViewAlyzerTraces | PanelKind::EtmFunctions | PanelKind::EtmCallGraph) { view.into_any_element() }
            else { view.cached(StyleRefinement::default().size_full()).into_any_element() };
        let mut chrome = TileChrome::new(id, CHROME, grip, content, p).radius(sp(self.view_style.radius));
        chrome = if grouped {
            chrome.tabs(&self.tab_strips.follow(id, panel, active), panels.iter().copied().enumerate().map(|(index, item)| {
                let tab = button(("debug-tab", item.id.0), self.panel_title(item.kind), p)
                    .child(self.agent_view_highlight(item.kind))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.activate_tab(id, index, cx);
                    }));
                let tab = self.draggable(tab, DragSource::Panel(item), cx);
                #[cfg(feature = "automation")]
                let tab = {
                    let geometry = self.tab_geometry.clone();
                    tab.relative().child(
                        canvas(
                            move |bounds, _, _| {
                                geometry.borrow_mut().insert(item.kind, bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                };
                let tip = format!("Close {}", self.panel_title(item.kind));
                let close = button(("debug-tab-close", item.id.0), "×", p)
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.layout.find_tile_of(item) == Some(id) {
                            this.close_panel(item, cx);
                        }
                    }));
                tiling::tab(tab, close, index == active, p)
                    .when(self.locating_panel == Some(item.kind), |d| {
                        d.bg(p.accent_soft).text_color(p.accent).border_color(p.accent)
                    })
            }))
        } else {
            chrome.controls(self.pane_controls(id, panel, p, cx))
        };
        if kind == PanelKind::EtmHistory {
            if let Some(menu) = self.core_layout_menu(panel, p, cx) {
                chrome = chrome.trailing(menu);
            }
            chrome = chrome.trailing(self.history_view_menu(cx));
        }
        let close = tiling::close(button(("debug-close", id), "×", p))
            .tooltip(move |window, cx| {
                Tooltip::new(if grouped { "Close all tabs in this view" } else { "Close this view" }).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                for member in this.layout.tile_items(id).unwrap_or_default() {
                    this.close_panel(member, cx);
                }
            }));
        let under_header = (grouped && kind.inspection()).then(|| {
            div()
                .h(sp(28.))
                .flex_shrink_0()
                .flex()
                .bg(p.surface_2)
                .border_b_1()
                .border_color(p.border)
                .child(self.pane_controls(id, panel, p, cx))
                .into_any_element()
        });
        let drop = self.panel_dragging.then(|| {
            tiling::drop_overlay(
                ("debug-drop", id),
                None,
                id,
                panels.to_vec(),
                p,
                cx,
                move |this: &mut Self, target, source, _| {
                    if let Some(target) = target {
                        target.apply(&mut this.layout, source, id);
                    }
                    this.panel_dragging = false;
                },
            )
        });
        let locator = self
            .locating_panel
            .is_some_and(|kind| panels.iter().any(|panel| panel.kind == kind))
            .then(|| self.panel_locator.clone())
            .flatten()
            .map(|locator| {
                locator
                    .cached(StyleRefinement::default().absolute().inset_0().size_full())
                    .into_any_element()
            });
        let tile = chrome
            .trailing(close)
            .trailing(self.agent_view_bar_highlight(kind))
            .under_header(under_header)
            .overlay(drop)
            .overlay(locator)
            .render(p);
        va_gpui_kit::frame::rounded_content(tile, sp(self.view_style.radius), p.surface).into_any_element()
    }

    fn pane_controls(
        &self,
        id: u64,
        panel: PanelInstance,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let kind = panel.kind;
        div()
            .id(("debug-header-controls", id))
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .overflow_x_scroll()
            .when(kind.inspection() && kind != PanelKind::Source, |d| {
                d.child(self.inspection_header(panel, p, cx))
            })
            .when(kind == PanelKind::Source, |d| {
                d.child(self.code_header(p, cx))
            })
    }

    pub(crate) fn activate_tab(&mut self, id: u64, index: usize, cx: &mut Context<Self>) {
        self.layout.activate(id, index);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{DebugWorkspace, PanelKind};
    use crate::CorePresentation;
    use gpui::{prelude::*, Bounds, Context, Entity, IntoElement, Pixels, Render, ScrollDelta,
               ScrollEvent, ScrollSource, TestAppContext, TouchPhase, VisualTestContext, Window, div, point, px};

    struct NarrowHeader(Entity<DebugWorkspace>);

    impl Render for NarrowHeader {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let content = self.0.update(cx, |workspace, cx| {
                let panel = PanelKind::Breakpoints.primary();
                let palette = va_gpui_kit::theme::current_palette(cx);
                if workspace.presentations.views[&panel.kind].mode == CorePresentation::Selected {
                    workspace.pane_controls(1, panel, &palette, cx).into_any_element()
                } else {
                    workspace.comparison(panel, &palette, cx)
                }
            });
            div().debug_selector(|| "header-viewport".into()).flex().w(px(135.)).h(px(32.)).child(content)
        }
    }

    fn render_header(cx: &mut TestAppContext, mode: CorePresentation) -> (Entity<DebugWorkspace>, VisualTestContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| {
            let mut workspace = DebugWorkspace::new();
            let mut setup = bkpt_debug_runtime::config::Setup::draft("header-test".into());
            setup.session.cores[0].label = "Application".into();
            let mut peer = setup.session.cores[0].clone();
            peer.role = "peer".into();
            setup.session.cores.push(peer);
            workspace.live.setup = Some(setup);
            workspace
        });
        let window = cx.add_window({
            let workspace = workspace.clone();
            move |window, cx| {
                workspace.update(cx, |view, cx| {
                    view.inputs(window, cx);
                    view.set_presentation(PanelKind::Breakpoints, mode, cx);
                });
                let header = cx.new(|_| NarrowHeader(workspace));
                gpui_component::Root::new(header, window, cx)
            }
        });
        (workspace, VisualTestContext::from_window(window.into(), cx))
    }

    fn bounds(visual: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_element_bounds(selector).expect(selector)
        })
    }

    fn scroll(visual: &mut VisualTestContext, viewport: Bounds<Pixels>, horizontal: f32) {
        visual.simulate_event(ScrollEvent {
            position: viewport.center(), delta: ScrollDelta::Pixels(point(px(horizontal), px(0.))),
            modifiers: Default::default(), touch_phase: TouchPhase::Moved, source: ScrollSource::Pointer,
        });
    }

    #[gpui::test]
    fn narrow_inspection_header_scrolls_without_overlapping_controls(cx: &mut TestAppContext) {
        let (workspace, mut visual) = render_header(cx, CorePresentation::Selected);
        let panel = PanelKind::Breakpoints.primary();
        let lane = workspace.read_with(cx, |view, _| view.presentations.views[&panel.kind].visible()[0]);
        let viewport = bounds(&mut visual, "header-viewport");
        let core = bounds(&mut visual, &format!("core-menu-{}", panel.kind as usize));
        assert!(viewport.contains(&core.center()));
        scroll(&mut visual, viewport, -500.);
        let image = bounds(&mut visual, &format!("image-menu-{}", lane.id.0));
        let layout = bounds(&mut visual, &format!("core-presentation-{}", panel.id.0));
        let refresh = bounds(&mut visual, &format!("inspection-refresh-{}", panel.id.0));
        assert!(image.right() <= layout.left() && layout.right() <= refresh.left(),
                "overlapping controls: {image:?}, {layout:?}, {refresh:?}");
        assert!(viewport.contains(&refresh.center()), "scrolling should reveal the final action");
        scroll(&mut visual, viewport, 500.);
        assert_eq!(bounds(&mut visual, &format!("core-menu-{}", panel.kind as usize)), core);
    }

    struct NarrowTile(Entity<DebugWorkspace>, Pixels);

    impl Render for NarrowTile {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let content = self.0.update(cx, |workspace, cx| {
                let palette = va_gpui_kit::theme::current_palette(cx);
                let id = workspace.layout.find_tile_of(PanelKind::CallStack.primary()).expect("the tile of the call stack");
                let panels = workspace.layout.tile_items(id).expect("its views");
                let active = panels.iter().position(|panel| workspace.layout.is_active(*panel)).expect("its open view");
                workspace.tile(id, &panels, active, &palette, cx)
            });
            div().debug_selector(|| "narrow-tile".into()).flex().w(self.1).h(px(200.)).child(content)
        }
    }

    #[gpui::test]
    fn a_narrow_tile_shows_the_tab_of_its_open_view(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let workspace = cx.new(|cx| {
            let mut workspace = DebugWorkspace::new();
            for view in [PanelKind::Registers, PanelKind::Breakpoints] {
                workspace.dock_view(view, PanelKind::CallStack, cx).unwrap();
            }
            workspace
        });
        let tile = cx.new(|_| NarrowTile(workspace.clone(), px(170.)));
        let window = cx.add_window({
            let (workspace, tile) = (workspace.clone(), tile.clone());
            move |window, cx| {
                workspace.update(cx, |view, cx| view.inputs(window, cx));
                gpui_component::Root::new(tile, window, cx)
            }
        });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        let resize = |visual: &mut VisualTestContext, width: f32| {
            tile.update(visual, |tile, cx| { tile.1 = px(width); cx.notify(); });
            visual.run_until_parked();
        };
        for view in [PanelKind::CallStack, PanelKind::Breakpoints, PanelKind::Registers, PanelKind::CallStack] {
            workspace.update(&mut visual, |workspace, cx| workspace.show_view(view, cx).unwrap());
            let tile = bounds(&mut visual, "narrow-tile");
            let tab = bounds(&mut visual, &format!("debug-tab-{}", view.primary().id.0));
            assert!(tab.left() >= tile.left() && tab.left() < tile.right() - px(40.), "{view:?}: {tab:?} in {tile:?}");
        }

        // The tile gets narrower while a view with its tab at the far end is open.
        resize(&mut visual, 700.);
        let last = workspace.update(&mut visual, |workspace, cx| {
            let id = workspace.layout.find_tile_of(PanelKind::CallStack.primary()).unwrap();
            let kind = workspace.layout.tile_items(id).unwrap().last().unwrap().kind;
            workspace.show_view(kind, cx).unwrap();
            kind
        });
        let selector = format!("debug-tab-{}", last.primary().id.0);
        let wide = bounds(&mut visual, &selector);
        assert!(wide.left() > bounds(&mut visual, "narrow-tile").left() + px(170.), "Every tab fits: {wide:?}");
        resize(&mut visual, 170.);
        let in_sight = |visual: &mut VisualTestContext| {
            let (tile, tab) = (bounds(visual, "narrow-tile"), bounds(visual, &selector));
            tab.left() >= tile.left() && tab.left() < tile.right() - px(40.)
        };
        assert!(in_sight(&mut visual));

        // Somebody looks at the other tabs. Drawing it again does not take that back.
        let strip = bounds(&mut visual, &selector);
        scroll(&mut visual, strip, 400.);
        for width in [171., 172.] {
            resize(&mut visual, width);
            bounds(&mut visual, "narrow-tile");
        }
        assert!(!in_sight(&mut visual));
    }

    #[gpui::test]
    fn narrow_split_header_scrolls_to_read_without_moving_the_other_lane(cx: &mut TestAppContext) {
        let (workspace, mut visual) = render_header(cx, CorePresentation::SideBySide);
        let lanes = workspace.read_with(cx, |view, _| view.presentations.views[&PanelKind::Breakpoints].visible());
        let header = bounds(&mut visual, &format!("inspection-lane-header-{}", lanes[0].id.0));
        let image = format!("image-menu-{}", lanes[0].id.0);
        let peer = format!("image-menu-{}", lanes[1].id.0);
        let first_image = bounds(&mut visual, &image);
        let peer_image = bounds(&mut visual, &peer);
        scroll(&mut visual, header, -500.);
        let read = bounds(&mut visual, &format!("lane-read-{}", lanes[0].id.0));
        let shifted_image = bounds(&mut visual, &image);
        assert!(shifted_image.left() < first_image.left(), "lane controls should scroll");
        assert!(shifted_image.right() <= read.left() && header.contains(&read.center()));
        assert_eq!(bounds(&mut visual, &peer), peer_image);
    }
}
