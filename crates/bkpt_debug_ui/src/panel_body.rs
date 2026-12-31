// SPDX-License-Identifier: GPL-3.0-or-later
//! Cached dock bodies, following ViewAlyzer-RS's weak-owner panel views.
use crate::{DebugPanel, DebugWorkspace, PanelInstance, PanelKind};
use gpui::{prelude::*, *};
use va_gpui_kit::theme::current_palette;

pub(crate) struct PanelBody {
    workspace: WeakEntity<DebugWorkspace>,
    panel: PanelInstance,
    flash_list: Option<Box<crate::flash::FlashListState>>,
    _observe: Subscription,
}

impl Render for PanelBody {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = self.panel;
        self.workspace
            .update(cx, |workspace, cx| {
                #[cfg(feature = "automation")]
                if panel.kind == PanelKind::CallStack {
                    workspace.variable_geometry.borrow_mut().clear();
                }
                let p = current_palette(cx);
                let _timing = workspace.perf.panel_scope(panel.kind);
                let content = match panel.kind {
                    PanelKind::Evidence => workspace.evidence_view(&p, window, cx),
                    PanelKind::DebugTimeline => workspace.debug_timeline_view(&p, window, cx),
                    PanelKind::CodeImpact => workspace
                        .code_impact_view(window, cx)
                        .map(IntoElement::into_any_element)
                        .unwrap_or_else(|| DebugPanel::new(panel.kind).render(&p).into_any_element()),
                    PanelKind::CapabilityGraph | PanelKind::Instruments | PanelKind::ViewAlyzerLog | PanelKind::ViewAlyzerTimeline | PanelKind::ViewAlyzerTraces => workspace
                        .host_view(panel.kind, window, cx)
                        .map(IntoElement::into_any_element)
                        .unwrap_or_else(|| DebugPanel::new(panel.kind).render(&p).into_any_element()),
                    PanelKind::Source => workspace.code_body(&p, cx),
                    PanelKind::Targets => {
                        if !self.flash_list.as_ref().is_some_and(|list| list.unchanged(workspace, cx)) {
                            self.flash_list = crate::flash::FlashListState::capture(workspace, cx);
                        }
                        workspace.target_workflow(&p, cx)
                    }
                    PanelKind::HardwareTrace => workspace.hardware_trace_view(&p, window, cx),
                    PanelKind::EtmHistory => workspace.history_view(&p, cx),
                    PanelKind::EtmFunctions => workspace.history_functions_view(&p, window, cx),
                    PanelKind::EtmCallGraph => workspace.history_call_graph_view(&p, cx),
                    PanelKind::Traces => workspace.traces_view(&p, cx),
                    PanelKind::Events => workspace.events_view(&p, window, cx),
                    PanelKind::ItmConsole => workspace.capture_view(false, &p, window, cx),
                    PanelKind::PcSampling => workspace.capture_view(true, &p, window, cx),
                    kind if kind.inspection() => workspace.comparison(panel, &p, cx),
                    kind => DebugPanel::new(kind).render(&p).into_any_element(),
                };
                // Cached views lay out their contents as a new root. Explicit bounds
                // prevent an auto-sized body from shrinking to its toolbar's width.
                if matches!(panel.kind, PanelKind::Traces | PanelKind::ViewAlyzerTraces) {
                    let viewport = if panel.kind == PanelKind::Traces { "traces-viewport" } else { "viewalyzer-traces-viewport" };
                    div().relative().size_full().min_h_0().min_w_0().overflow_hidden()
                        .child(div().absolute().inset_0().flex().debug_selector(move || viewport.into()).child(content))
                        .into_any_element()
                } else {
                    div().size_full().flex().child(content).into_any_element()
                }
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

impl DebugWorkspace {
    pub(crate) fn panel_body(
        &self,
        panel: PanelInstance,
        cx: &mut Context<Self>,
    ) -> Entity<PanelBody> {
        if let Some(view) = self.panel_bodies.borrow().get(&panel) {
            return view.clone();
        }
        let workspace = cx.entity();
        let view = cx.new(|cx| PanelBody {
            workspace: workspace.downgrade(),
            panel,
            flash_list: None,
            _observe: cx.observe(&workspace, |body: &mut PanelBody, workspace, cx| {
                if !body.flash_list.as_ref().is_some_and(|list| list.unchanged(workspace.read(cx), cx)) {
                    // Hidden panels may not render again before the next build.
                    // Release the previous launch and its open image handles now.
                    body.flash_list = None;
                    cx.notify();
                }
            }),
        });
        self.panel_bodies.borrow_mut().insert(panel, view.clone());
        view
    }

    pub(crate) fn prune_panel_bodies(&mut self) {
        self.panel_bodies
            .borrow_mut()
            .retain(|panel, _| self.layout.is_open(*panel));
        if !self.layout.is_open(PanelKind::Traces.primary()) {
            self.live.trace_ui.controls.borrow_mut().clear();
        } else {
            let tiles = self.live.trace_ui.charts.borrow().layout.tile_ids();
            self.live
                .trace_ui
                .controls
                .borrow_mut()
                .retain(|id, _| tiles.contains(id));
        }
        #[cfg(feature = "automation")]
        if !self.panels().iter().any(|p| p.kind == PanelKind::CallStack) {
            self.variable_geometry.borrow_mut().clear();
        }
    }

    pub(crate) fn notify_panel_bodies(&self, kinds: &[PanelKind], cx: &mut Context<Self>) {
        if !self.notify_existing_panel_bodies(kinds, cx) {
            // First render / restored layout: construct the views before routing.
            cx.notify();
        }
    }

    pub(crate) fn notify_existing_panel_bodies(&self, kinds: &[PanelKind], cx: &mut Context<Self>) -> bool {
        let views: Vec<_> = self
            .panel_bodies
            .borrow()
            .iter()
            .filter(|(panel, _)| kinds.contains(&panel.kind) && self.layout.is_open(**panel))
            .map(|(_, view)| view.clone())
            .collect();
        let notified = !views.is_empty();
        for view in views {
            view.update(cx, |_, cx| cx.notify());
        }
        notified
    }

    pub(crate) fn notify_live_samples(&self, cx: &mut Context<Self>) {
        if self.live.trace_ui.acquisition.show_line_hits {
            self.sync_live_sample_counts(cx);
        }
        if self.has_inline_watches() {
            self.sync_inline_values(cx);
        }
        // Watch shows live values, Symbols and Peripherals what is watched of theirs,
        // and Hardware Trace activity and loss.
        self.notify_panel_bodies(
            &[
                PanelKind::Traces,
                PanelKind::Events,
                PanelKind::Watch,
                PanelKind::Symbols,
                PanelKind::Peripherals,
                PanelKind::HardwareTrace,
                PanelKind::ItmConsole,
                PanelKind::PcSampling,
            ],
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::{DebugWorkspace, PanelKind};
    use gpui::AppContext;
    use std::{cell::Cell, rc::Rc};

    #[gpui::test]
    fn a_new_sample_draws_the_views_that_show_it_and_no_others(cx: &mut gpui::TestAppContext) {
        let workspace = cx.new(|_| DebugWorkspace::new());
        let kinds = [PanelKind::Watch, PanelKind::Symbols, PanelKind::Peripherals, PanelKind::HardwareTrace, PanelKind::Registers];
        let drawn = kinds.map(|kind| {
            let count = Rc::new(Cell::new(0));
            let body = workspace.update(cx, |workspace, cx| {
                workspace.layout.open(kind.primary(), true);
                workspace.panel_body(kind.primary(), cx)
            });
            cx.update(|cx| cx.observe(&body, { let count = count.clone(); move |_, _| count.set(count.get() + 1) }).detach());
            count
        });
        cx.run_until_parked();
        drawn.iter().for_each(|count| count.set(0));
        workspace.update(cx, |workspace, cx| workspace.notify_live_samples(cx));
        cx.run_until_parked();
        assert_eq!(drawn.map(|count| count.get()), [1, 1, 1, 1, 0], "{kinds:?}");
    }
}
