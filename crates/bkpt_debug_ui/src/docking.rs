// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{CorePresentation, DebugWorkspace, PanelInstance, PanelKind, ViewAlyzerTools};
use gpui::{App, Context, Window};
use va_gpui_kit::tiling::{DragSource, DropTarget};

/// Neutral Explorer payload. File reads and document ownership stay with the host.
pub struct FileDrag {
    pub path: std::path::PathBuf,
}

/// One view as the agent's view list reports it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ViewRow {
    #[serde(skip)]
    pub kind: PanelKind,
    pub title: &'static str,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    pub open: bool,
    /// The view is the shown tab of its tile.
    pub shown: bool,
    /// The other views in the same tab group, by title.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub grouped_with: Vec<&'static str>,
}

impl CorePresentation {
    /// A presentation by the name automation and the agent use for it.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "selected" => Some(Self::Selected),
            "side-by-side" => Some(Self::SideBySide),
            "stacked" => Some(Self::Stacked),
            _ => None,
        }
    }
}

impl DebugWorkspace {
    pub(crate) fn group_view(&mut self, panel: PanelInstance, target: PanelInstance) -> Result<(), String> {
        let tile = self.layout.tile_ids().into_iter().find(|id| self.layout.tile_items(*id).is_some_and(|p| p.contains(&target)))
            .ok_or("Drop target is not open")?;
        if !self.layout.is_open(panel) { return Err("Dragged view is not open".into()) }
        DropTarget::Group.apply(&mut self.layout, DragSource::Panel(panel), tile);
        Ok(())
    }

    /// The view the Views menu shows under `title`, in any case.
    pub fn view_named(&self, title: &str) -> Option<PanelKind> {
        let title = title.trim();
        PanelKind::ALL
            .into_iter()
            .find(|kind| kind.matches_title(title) || self.panel_title(*kind).eq_ignore_ascii_case(title))
    }

    /// Every view title the Views menu can show, for a refusal that lists them.
    pub fn view_titles(&self) -> Vec<&'static str> {
        PanelKind::ALL.into_iter().map(|kind| self.panel_title(kind)).collect()
    }

    /// Why the Views menu does not offer `kind` now, or `None` when it does.
    pub fn view_refusal(&self, kind: PanelKind, cx: &App) -> Option<String> {
        let title = self.panel_title(kind);
        if !self.panel_available(kind) {
            return Some(format!("{title} is not available for the current target"));
        }
        let viewalyzer = matches!(kind, PanelKind::ViewAlyzerLog | PanelKind::ViewAlyzerTimeline | PanelKind::ViewAlyzerTraces);
        let hosted = viewalyzer || matches!(kind, PanelKind::CapabilityGraph | PanelKind::Instruments);
        if (hosted && !self.has_host_view(kind))
            || (viewalyzer && self.transport_tools.is_none())
            || (kind == PanelKind::CodeImpact && !self.has_code_impact())
        {
            return Some(format!("{title} is not available in this host"));
        }
        if viewalyzer && !ViewAlyzerTools::enabled(cx) {
            return Some("Enable ViewAlyzer in Views first".into());
        }
        None
    }

    /// Each view with whether it is available, open and shown, and the views
    /// that share its tab group.
    pub fn view_rows(&self, cx: &App) -> Vec<ViewRow> {
        PanelKind::ALL
            .into_iter()
            .map(|kind| {
                let panel = kind.primary();
                let unavailable_reason = self.view_refusal(kind, cx);
                let grouped_with = self
                    .layout
                    .find_tile_of(panel)
                    .and_then(|tile| self.layout.tile_items(tile))
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|other| *other != panel)
                    .map(|other| self.panel_title(other.kind))
                    .collect();
                ViewRow {
                    kind,
                    title: self.panel_title(kind),
                    available: unavailable_reason.is_none(),
                    unavailable_reason,
                    open: self.layout.is_open(panel),
                    shown: self.layout.is_active(panel),
                    grouped_with,
                }
            })
            .collect()
    }

    /// Makes an open view the shown tab of its tile.
    pub fn show_view(&mut self, kind: PanelKind, cx: &mut Context<Self>) -> Result<(), String> {
        let panel = kind.primary();
        let (tile, index) = self
            .layout
            .tile_ids()
            .into_iter()
            .find_map(|id| self.layout.tile_items(id)?.iter().position(|item| item == &panel).map(|index| (id, index)))
            .ok_or("View is not open")?;
        self.activate_tab(tile, index, cx);
        Ok(())
    }

    /// Puts `kind` in the tab group of `with`, as dropping its tab there does.
    pub fn dock_view(&mut self, kind: PanelKind, with: PanelKind, cx: &mut Context<Self>) -> Result<(), String> {
        self.group_view(kind.primary(), with.primary())?;
        cx.notify();
        Ok(())
    }

    /// Why an agent may not open `kind` with `mode`: the Views menu would not
    /// offer it, or the view cannot show cores that way.
    pub fn view_open_refusal(&self, kind: PanelKind, mode: Option<CorePresentation>, cx: &App) -> Option<String> {
        if let Some(reason) = self.view_refusal(kind, cx) {
            return Some(reason);
        }
        let title = self.panel_title(kind);
        let mode = mode.filter(|mode| *mode != CorePresentation::Selected)?;
        if !kind.has_core_lanes() && !kind.viewalyzer() {
            return Some(format!("{title} shows one core at a time"));
        }
        if self.live.setup.as_ref().is_none_or(|setup| setup.session.cores.len() < 2) {
            let shown = if mode == CorePresentation::Stacked { "stacked" } else { "side by side" };
            return Some(format!("{title} can show cores {shown} only when the debug setup has more than one core"));
        }
        None
    }

    /// Opens `kind` as the Views menu does, which never moves keyboard
    /// focus, with its core inputs in place before `mode` shows its lanes.
    pub fn open_view(&mut self, kind: PanelKind, mode: Option<CorePresentation>, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_panel(kind, cx);
        self.inputs(window, cx);
        if let Some(mode) = mode {
            self.set_presentation(kind, mode, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use va_gpui_kit::tiling::{target_for, DragSource, DropTarget};
    use crate::PanelKind;
    use gpui::{point, px, size, Bounds, Pixels, Point};
    use va_gpui_kit::layout::{DropEdge, Layout, LayoutNode, SplitAxis};

    fn area() -> Bounds<Pixels> {
        Bounds::new(point(px(30.), px(50.)), size(px(800.), px(200.)))
    }

    #[test]
    fn top_and_bottom_cover_the_full_width_including_near_corners() {
        let area = area();
        for x in [0.02, 0.3, 0.5, 0.7, 0.98] {
            for (y, edge, top) in [(0.01, DropEdge::Top, 50.), (0.99, DropEdge::Bottom, 150.)] {
                let target = DropTarget::at(
                    area,
                    area.origin + point(area.size.width * x, area.size.height * y),
                )
                .unwrap();
                assert_eq!(target, DropTarget::Split(edge));
                assert_eq!(
                    target.preview(area),
                    Bounds::new(point(px(30.), px(top)), size(px(800.), px(100.)))
                );
            }
        }
    }

    #[test]
    fn side_previews_span_the_full_height() {
        for (x, edge, left) in [(31., DropEdge::Left, 30.), (829., DropEdge::Right, 430.)] {
            let target = DropTarget::at(area(), point(px(x), px(150.))).unwrap();
            assert_eq!(target, DropTarget::Split(edge));
            assert_eq!(
                target.preview(area()),
                Bounds::new(point(px(left), px(50.)), size(px(400.), px(200.)))
            );
        }
    }

    #[test]
    fn center_groups_but_boundary_and_outside_do_not() {
        assert_eq!(
            DropTarget::at(area(), point(px(430.), px(150.))),
            Some(DropTarget::Group)
        );
        assert_eq!(DropTarget::Group.preview(area()), area());
        assert_eq!(
            DropTarget::at(area(), point(px(430.), px(100.))),
            Some(DropTarget::Split(DropEdge::Top))
        );
        assert_eq!(DropTarget::at(area(), point(px(29.), px(150.))), None);
        assert_eq!(DropTarget::at(Bounds::default(), Point::default()), None);
    }

    #[test]
    fn a_view_cannot_dock_onto_itself_but_can_split_out_of_a_group() {
        let code = PanelKind::Source.primary();
        let stack = PanelKind::CallStack.primary();
        assert_eq!(
            target_for(area(), point(px(430.), px(51.)), 1, &[code], DragSource::Panel(code)),
            None
        );
        assert_eq!(
            target_for(area(), point(px(430.), px(150.)), 1, &[code, stack], DragSource::Panel(code)),
            None
        );
        assert_eq!(
            target_for(area(), point(px(430.), px(51.)), 1, &[code, stack], DragSource::Panel(code)),
            Some(DropTarget::Split(DropEdge::Top))
        );
    }

    #[test]
    fn dragging_the_grip_moves_all_tabs_and_keeps_the_selected_view() {
        let code = PanelKind::Source.primary();
        let trace = PanelKind::HardwareTrace.primary();
        let stack = PanelKind::CallStack.primary();
        let registers = PanelKind::Registers.primary();
        let mut layout = Layout::empty();
        layout.root = Some(layout.make_tile(vec![code, trace], 1));
        layout.append_bottom(stack);
        let source = layout.tile_ids()[0];
        let destination = layout.tile_ids()[1];
        layout.add_to_tile(registers, destination);
        let drag = DragSource::Tile { id: source, anchor: trace };

        for pointer in [point(px(31.), px(150.)), point(px(430.), px(150.))] {
            assert_eq!(target_for(area(), pointer, source, &[code, trace], drag), None);
        }
        DropTarget::Group.apply(&mut layout, DragSource::Tile { id: source, anchor: stack }, destination);
        layout.move_tile(source, u64::MAX, Some(DropEdge::Top));
        assert_eq!(layout.tile_items(source), Some(vec![code, trace]));
        DropTarget::Split(DropEdge::Right).apply(&mut layout, drag, destination);
        assert_eq!(layout.tile_ids(), vec![destination, source]);
        assert_eq!(layout.tile_items(source), Some(vec![code, trace]));
        assert!(matches!(layout.root(), Some(LayoutNode::Split { axis: SplitAxis::Horizontal, children, .. })
            if matches!(children.last(), Some(LayoutNode::Tile { active: 1, .. }))));

        DropTarget::Group.apply(&mut layout, drag, destination);
        assert!(matches!(layout.root(), Some(LayoutNode::Tile { id, panels, active: 3 })
            if *id == destination && panels == &[stack, registers, code, trace]));
    }

    #[gpui::test]
    fn the_group_grip_and_tab_labels_drag_different_items(cx: &mut gpui::TestAppContext) {
        use gpui::{AppContext, MouseButton, VisualTestContext};
        cx.update(gpui_component::init);
        let code = PanelKind::Source.primary();
        let trace = PanelKind::HardwareTrace.primary();
        let stack = PanelKind::CallStack.primary();
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        let (group, target) = workspace.update(cx, |workspace, _| {
            let layout = &mut workspace.layout;
            *layout = Layout::empty();
            layout.root = Some(layout.make_tile(vec![code, trace], 1));
            layout.append_bottom(stack);
            (layout.find_tile_of(trace).unwrap(), layout.find_tile_of(stack).unwrap())
        });
        let content = workspace.clone();
        let window = cx.add_window(move |window, cx| gpui_component::Root::new(content, window, cx));
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        let drag_to_right_edge = |visual: &mut VisualTestContext, selector: String| {
            let (start, end) = visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                let start = window.debug_element_bounds(&selector).unwrap().center();
                let close = window.debug_element_bounds(&format!("debug-close-{target}")).unwrap();
                (start, close.center() + point(px(0.), px(60.)))
            });
            let left = MouseButton::Left;
            visual.simulate_mouse_down(start, left, Default::default());
            visual.simulate_mouse_move(start + point(px(12.), px(0.)), left, Default::default());
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.simulate_mouse_move(end, left, Default::default());
            visual.simulate_mouse_up(end, left, Default::default());
        };

        drag_to_right_edge(&mut visual, format!("debug-grip-{group}"));
        workspace.read_with(&visual, |workspace, _| {
            assert_eq!(workspace.layout.tile_ids(), vec![target, group]);
            assert_eq!(workspace.layout.tile_items(group), Some(vec![code, trace]));
            assert!(workspace.layout.is_active(trace));
        });
        drag_to_right_edge(&mut visual, format!("debug-tab-{}", code.id.0));
        workspace.read_with(&visual, |workspace, _| {
            assert_eq!(workspace.layout.tile_count(), 3);
            assert_eq!(workspace.layout.tile_items(group), Some(vec![trace]));
        });
    }

    #[gpui::test]
    fn opening_an_explorer_file_reveals_hidden_or_closed_code(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let code = PanelKind::Source.primary();
            let trace = PanelKind::HardwareTrace.primary();
            workspace.layout = Layout::empty();
            workspace.layout.root = Some(workspace.layout.make_tile(vec![code, trace], 1));
            workspace.reveal_project_file(cx);
            assert!(matches!(workspace.layout.root(), Some(LayoutNode::Tile { panels, active: 0, .. })
                if panels == &[code, trace]));

            workspace.layout.activate(workspace.layout.tile_ids()[0], 1);
            workspace.code_mode = crate::CodeMode::Disassembly;
            workspace.reveal_project_file(cx);
            workspace.reveal_project_file(cx);
            assert!(workspace.layout.is_active(code));
            assert_eq!(workspace.panels().len(), 2);
            assert_eq!(workspace.code_mode, crate::CodeMode::Mixed);

            workspace.layout.close(code);
            workspace.reveal_project_file(cx);
            assert!(matches!(workspace.layout.root(), Some(LayoutNode::Tile { panels, active: 1, .. })
                if panels == &[trace, code]));
        });
    }

    #[gpui::test]
    fn an_agent_names_views_by_their_menu_title_and_arranges_them(cx: &mut gpui::TestAppContext) {
        use crate::CorePresentation;
        use gpui::AppContext;
        let workspace = cx.new(|_| crate::DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            assert_eq!(workspace.view_named(" call stack "), Some(PanelKind::CallStack));
            assert_eq!(workspace.view_named("Targets"), Some(PanelKind::Targets));
            assert_eq!(workspace.view_named("System Graph"), Some(PanelKind::CapabilityGraph));
            assert_eq!(workspace.view_named("Stack"), None);
            assert!(workspace.view_titles().contains(&"ViewAlyzer Timeline"));
            assert_eq!(CorePresentation::from_name("side-by-side"), Some(CorePresentation::SideBySide));
            assert_eq!(CorePresentation::from_name("tiled"), None);

            let code = PanelKind::Source.primary();
            let stack = PanelKind::CallStack.primary();
            let registers = PanelKind::Registers.primary();
            workspace.layout = Layout::empty();
            workspace.layout.root = Some(workspace.layout.make_tile(vec![code, stack], 0));
            workspace.layout.append_bottom(registers);
            assert_eq!(workspace.dock_view(PanelKind::Memory, PanelKind::Source, cx), Err("Dragged view is not open".into()));
            assert_eq!(workspace.dock_view(PanelKind::Registers, PanelKind::Watch, cx), Err("Drop target is not open".into()));
            assert_eq!(workspace.dock_view(PanelKind::Registers, PanelKind::Source, cx), Ok(()));
            assert_eq!(workspace.layout.tile_count(), 1);
            let rows = workspace.view_rows(cx);
            let row = |title: &str| rows.iter().find(|row| row.title == title).cloned().expect(title);
            assert_eq!(row("Code").grouped_with, ["Call Stack", "Registers"]);
            assert!(row("Registers").open && row("Registers").shown);
            assert!(!row("Memory").open && row("Memory").available && row("Memory").grouped_with.is_empty());
            assert_eq!(row("ViewAlyzer Log").unavailable_reason.as_deref(), Some("ViewAlyzer Log is not available in this host"));

            assert_eq!(workspace.show_view(PanelKind::CallStack, cx), Ok(()));
            assert!(workspace.layout.is_active(stack));
            assert_eq!(workspace.show_view(PanelKind::Memory, cx), Err("View is not open".into()));

            assert!(workspace.view_open_refusal(PanelKind::ViewAlyzerTimeline, None, cx).is_some());
            let refused = workspace.view_open_refusal(PanelKind::Events, Some(CorePresentation::Stacked), cx);
            assert!(refused.is_some_and(|reason| reason.contains("one core at a time")));
            let refused = workspace.view_open_refusal(PanelKind::Watch, Some(CorePresentation::SideBySide), cx);
            assert!(refused.is_some_and(|reason| reason.contains("more than one core")));
            assert_eq!(workspace.view_open_refusal(PanelKind::Events, Some(CorePresentation::Selected), cx), None);
            assert_eq!(workspace.view_open_refusal(PanelKind::Watch, None, cx), None);

            workspace.live.snapshot.architecture = Some("riscv".into());
            let refused = workspace.view_open_refusal(PanelKind::ItmConsole, None, cx);
            assert_eq!(refused.as_deref(), Some("ITM Console is not available for the current target"));
        });
    }

    #[test]
    fn releasing_at_an_edge_splits_while_releasing_in_the_center_groups() {
        let code = PanelKind::Source.primary();
        let stack = PanelKind::CallStack.primary();
        for (pointer, split) in [
            (point(px(430.), px(51.)), true),
            (point(px(430.), px(150.)), false),
        ] {
            let mut layout = Layout::empty();
            layout.root = Some(layout.new_tile(vec![code]));
            let tile = layout.tile_ids()[0];
            layout.open(stack, true);
            DropTarget::at(area(), pointer)
                .unwrap()
                .apply(&mut layout, DragSource::Panel(stack), tile);
            if split {
                let Some(LayoutNode::Split { axis, children, .. }) = &layout.root else {
                    panic!("expected a split")
                };
                assert_eq!(*axis, SplitAxis::Vertical);
                assert!(
                    matches!(&children[0], LayoutNode::Tile { panels, .. } if panels == &[stack])
                );
                assert_eq!(layout.tile_count(), 2);
            } else {
                assert_eq!(layout.tile_count(), 1);
                assert_eq!(layout.tile_items(tile), Some(vec![code, stack]));
                assert!(matches!(layout.root(), Some(LayoutNode::Tile { active: 1, .. })));
                layout.activate(tile, 0);
                let saved = va_gpui_kit::saved_layout::SavedLayout::capture(&layout, |p| *p);
                let mut restored = saved.restore(|p| Some(*p)).unwrap();
                assert!(matches!(restored.root(), Some(LayoutNode::Tile { active: 0, panels, .. }) if panels == &[code, stack]));
                restored.close(code);
                assert_eq!(restored.open_panels(), vec![stack]);
                assert!(matches!(restored.root(), Some(LayoutNode::Tile { active: 0, .. })));
            }
        }
    }
}
