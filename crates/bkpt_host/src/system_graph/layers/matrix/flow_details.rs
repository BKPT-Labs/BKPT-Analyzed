// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Assembly, Card, Mode, SystemGraphView, blocks};
use crate::system_graph::{model::Connection, proposals::{FlowRow, SelectedFlow}};
use gpui::{prelude::*, *};
use gpui_component::{Sizable, button::Button};
use std::{
    rc::Rc,
    sync::{Arc, Weak},
};
use va_gpui_kit::theme::{Palette, sp};

pub(super) struct Target {
    pub(super) id: usize,
    pub(super) layer: String,
    pub(super) assembly: Weak<Assembly>,
    projected: bool,
    bundle: Option<(usize, Option<String>, Option<String>)>,
    layout: Option<(std::rc::Weak<blocks::Overview>, Option<blocks::Pick>)>,
}

impl SystemGraphView {
    pub(in crate::system_graph) fn navigate_to_proposed_flow(
        &mut self,
        flow: &FlowRow,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let assembly = self.assembly.clone().ok_or("The graph is still loading.")?;
        let topology = self.topology(&assembly);
        let projected = assembly.connections.iter().any(|connection| {
            let Connection::Documented(record) = connection else {
                return false;
            };
            record.provenance["occurrence"].as_str() == Some(&flow.owner)
                && record.provenance["relation"].as_str() == Some(&flow.relation)
                && record.provenance["source_preview"] == true
                && record.endpoints[0] == flow.from_endpoint
                && record.endpoints[1] == flow.to_endpoint
        });
        let ancestry = |instance: &str| {
            topology
                .path(instance)
                .ok_or_else(|| format!("The graph no longer contains {instance}."))
        };
        let owner = ancestry(&flow.owner)?;
        let from = ancestry(&flow.from_endpoint.instance)?;
        let to = ancestry(&flow.to_endpoint.instance)?;
        let shared = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
        let layer = if projected {
            from.get(shared.saturating_sub(1))
        } else {
            owner.last()
        }
        .ok_or("Cannot locate the flow's layer.")?
        .clone();
        let bundle = projected.then(|| topology.proposed_flow_bundle(&layer, &flow.from_endpoint, &flow.to_endpoint)).flatten();
        self.navigate(&layer);
        self.wiring_detail = false;
        let state = &mut self.layer_canvas.matrix;
        state.mode = Some(Mode::Diagram);
        state.before_route = None;
        state.detail_hidden = false;
        state.zoom = None;
        state.raised.clear();
        state.picks.clear();
        state.carried = None;
        state.review = None;
        state.detail_scroll = Default::default();
        state.proposed_flow = Some(Target {
            id: flow.id,
            layer,
            assembly: Arc::downgrade(&assembly),
            projected,
            bundle,
            layout: None,
        });
        cx.notify();
        Ok(())
    }
}

impl Target {
    pub(super) fn shown(
        &mut self,
        overview: Option<&Rc<blocks::Overview>>,
        card: &Card,
    ) -> (Option<blocks::Pick>, &'static str) {
        if !self.projected {
            return (
                None,
                "The projection omitted this connection.",
            );
        }
        let pick = overview.and_then(|overview| {
            if let Some((layout, pick)) = &self.layout
                && layout.as_ptr() == Rc::as_ptr(overview)
            {
                return *pick;
            }
            let pick = self.bundle.as_ref().and_then(|(chain, from, to)| {
                overview.proposed_flow_pick(card, *chain, from.as_deref(), to.as_deref())
            });
            self.layout = Some((Rc::downgrade(overview), pick));
            pick
        });
        let message = if pick.is_some() {
            "The highlighted bundle carries this connection."
        } else {
            "This layer has no separate wire for this connection."
        };
        (pick, message)
    }
}

pub(super) fn panel(
    action: Rc<SelectedFlow>,
    status: &'static str,
    p: Palette,
    scroll: &UniformListScrollHandle,
    cx: &Context<SystemGraphView>,
) -> (Div, AnyElement) {
    let flow = &action.row;
    let accept = action.clone();
    let heading = div()
        .p(sp(8.))
        .flex()
        .flex_col()
        .items_start()
        .gap(sp(4.))
        .child(
            div()
                .text_size(sp(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .child("Proposed signal flow"),
        )
        .child(
            Button::new("system-detail-accept-flow")
                .small()
                .label("Accept this flow")
                .debug_selector(|| "system-detail-accept-flow".into())
                .on_click(cx.listener(move |view, _, _, cx| {
                    let result = view.accept_selected_flow(&accept, cx);
                    view.report_refusal(result, cx);
                })),
        );
    let mut evidence = div()
        .id("system-flow-evidence")
        .debug_selector(|| "system-flow-evidence".into())
        .size_full()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&scroll.0.borrow().base_handle)
        .px(sp(9.))
        .py(sp(4.))
        .text_size(sp(12.))
        .child(div().pb(sp(5.)).whitespace_normal().text_color(p.text_dim).child(status));
    for (label, value) in [
        ("From", Some(flow.from.as_str())),
        ("To", Some(flow.to.as_str())),
        ("Relation", Some(flow.relation.as_str())),
        ("Owner", Some(flow.owner.as_str())),
        ("Source", Some(flow.source.as_str())),
        ("Locator", Some(flow.locator.as_str())),
        ("Condition", flow.condition.as_deref()),
    ] {
        if let Some(value) = value {
            evidence = evidence.child(
                div()
                    .pb(sp(5.))
                    .whitespace_normal()
                    .child(div().text_size(sp(10.)).text_color(p.text_dim).child(label))
                    .child(value.to_owned()),
            );
        }
    }
    (heading, evidence.into_any_element())
}
