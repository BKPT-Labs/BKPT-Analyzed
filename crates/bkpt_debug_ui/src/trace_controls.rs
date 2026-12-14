// SPDX-License-Identifier: GPL-3.0-or-later
//! Cache chart headers while painting changing values in their reserved slots.
use crate::{
    trace_charts::{Signal, Style},
    DebugWorkspace,
};
use gpui::{prelude::*, *};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};
use va_gpui_kit::theme::{current_palette, sp};

pub(crate) type ValueSlots = Rc<RefCell<BTreeMap<u64, (Bounds<Pixels>, ContentMask<Pixels>)>>>;
#[derive(Clone, PartialEq)]
pub(crate) struct ChartLabel {
    pub id: u64,
    pub label: String,
    pub color: Rgba,
    pub instrument: bool,
    pub value_width: f32,
}

pub(crate) struct ChartControls {
    workspace: WeakEntity<DebugWorkspace>,
    tile: u64,
    ids: Vec<u64>,
    selected: u64,
    style: Style,
    labels: Vec<ChartLabel>,
    slots: ValueSlots,
    _observe: Subscription,
}
impl Render for ChartControls {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.chart_header_content(
                    self.tile,
                    &self.labels,
                    &self.ids,
                    self.selected,
                    self.style.clone(),
                    self.slots.clone(),
                    &current_palette(cx),
                    cx,
                )
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}
impl DebugWorkspace {
    pub(crate) fn chart_controls(
        &self,
        tile: u64,
        signals: &[Signal],
        selected: u64,
        style: Style,
        values: Vec<(u64, String, Rgba)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ids: Vec<_> = signals.iter().map(|signal| signal.id).collect();
        let labels: Vec<_> = signals
            .iter()
            .zip(&values)
            .map(|(signal, (_, value, color))| ChartLabel {
                id: signal.id,
                label: signal.label.clone(),
                color: *color,
                instrument: signal.clock == crate::trace_charts::INSTRUMENT_CLOCK,
                // Grow only when a value no longer fits. Ordinary numeric updates
                // never change layout; wide values remain readable without truncation.
                value_width: (value.len() as f32 * 7.).max(84.),
            })
            .collect();
        let existing = self.live.trace_ui.controls.borrow().get(&tile).cloned();
        let view = if let Some(view) = existing {
            let state = view.read(cx);
            let labels: Vec<_> = labels
                .into_iter()
                .map(|mut label| {
                    if let Some(old) = state.labels.iter().find(|old| old.id == label.id) {
                        label.value_width = label.value_width.max(old.value_width);
                    }
                    label
                })
                .collect();
            if state.labels != labels || state.selected != selected || state.style != style {
                view.update(cx, |state, cx| {
                    state.ids = ids.clone();
                    state.labels = labels;
                    state.selected = selected;
                    state.style = style;
                    cx.notify();
                });
            }
            view
        } else {
            let workspace = cx.entity();
            let view = cx.new(|cx| ChartControls {
                workspace: workspace.downgrade(),
                tile,
                ids,
                selected,
                style,
                labels,
                slots: Default::default(),
                _observe: cx.observe(&workspace, |_, _, cx| cx.notify()),
            });
            self.live
                .trace_ui
                .controls
                .borrow_mut()
                .insert(tile, view.clone());
            view
        };
        let slots = view.read(cx).slots.clone();
        let content = AnyView::from(view).cached(
            StyleRefinement::default()
                .w_full()
                .h(sp(va_presentation::traces::CONTROL_BAR_H))
                .flex_shrink_0(),
        );
        div()
            .relative()
            .w_full()
            .h(sp(va_presentation::traces::CONTROL_BAR_H))
            .flex_shrink_0()
            .child(content)
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, window, cx| {
                        for (id, value, color) in &values {
                            if let Some((bounds, mask)) = slots.borrow().get(id) {
                                window.with_content_mask(Some(mask.clone()), |window| {
                                    crate::trace_chart_types::paint_text(
                                        window,
                                        cx,
                                        value,
                                        bounds.origin,
                                        sp(10.5),
                                        *color,
                                        false,
                                    );
                                });
                            }
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .into_any_element()
    }
}
