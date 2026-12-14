// SPDX-License-Identifier: GPL-3.0-or-later
use super::{FLOW_PAGE_SIZE, FlowReview, FlowRow, Key, SystemGraphView};
use gpui::{prelude::*, *};
use gpui_component::{Disableable, Sizable, button::Button, popover::PopoverState};
use std::rc::Rc;
use util::ResultExt as _;
use va_gpui_kit::theme::{current_palette, sp};

const HEIGHT: f32 = 43.;

/// Both actions address the graph and evidence the engineer saw in this page.
struct DisplayedFlows {
    owner: WeakEntity<SystemGraphView>,
    key: Key,
    digest: Option<String>,
    flows: FlowReview,
}

pub(super) fn section(
    owner: &WeakEntity<SystemGraphView>,
    key: &Key,
    digest: Option<&str>,
    flows: &FlowReview,
    max_height: Pixels,
    cx: &mut Context<PopoverState>,
) -> Div {
    let (offset, page, error, writing) = owner
        .read_with(cx, |view, _| {
            (
                view.proposals.flow_offset,
                view.proposals.flow_page.clone(),
                view.proposals.flow_error.clone(),
                view.proposals.flow_writing.is_some(),
            )
        })
        .unwrap_or_default();
    let count = page.as_ref().map_or(0, |page| page.rows.len());
    let label = if count == 0 {
        format!("Source flows ({})", flows.pending)
    } else {
        format!(
            "Source flows · {}–{} of {}",
            offset + 1,
            offset + count,
            flows.pending
        )
    };
    let mut header = div().flex().items_center().gap(sp(4.)).child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(sp(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(label),
    );
    if offset > 0 || flows.pending > FLOW_PAGE_SIZE {
        let previous = (offset > 0).then(|| offset.saturating_sub(FLOW_PAGE_SIZE));
        let next = page.as_ref().and_then(|page| page.next_offset);
        for (id, label, destination) in [
            ("system-flow-review-previous", "Previous", previous),
            ("system-flow-review-next", "Next", next),
        ] {
            let owner = owner.clone();
            header = header.child(
                Button::new(id)
                    .xsmall()
                    .label(label)
                    .debug_selector(move || id.into())
                    .disabled(writing || destination.is_none())
                    .on_click(cx.listener(move |_: &mut PopoverState, _, _, cx| {
                        if let Some(offset) = destination {
                            owner
                                .update(cx, |view, cx| view.change_flow_page(offset, cx))
                                .log_err();
                        }
                    })),
            );
        }
    }
    let panel = div()
        .min_w_0()
        .flex_none()
        .flex()
        .flex_col()
        .gap(sp(3.))
        .child(header);
    let palette = current_palette(cx);
    if let Some(error) = error {
        return panel.child(
            div()
                .text_size(sp(11.))
                .text_color(palette.warn)
                .child(error),
        );
    }
    let Some(page) = page else {
        return panel.child(
            div()
                .text_size(sp(11.))
                .text_color(palette.text_dim)
                .child("Loading source flows…"),
        );
    };
    let shown = Rc::new(DisplayedFlows {
        owner: owner.clone(),
        key: key.clone(),
        digest: digest.map(str::to_owned),
        flows: flows.clone(),
    });
    let list = uniform_list(
        SharedString::from(format!("system-flow-review-page-{offset}")),
        count,
        cx.processor(
            move |_: &mut PopoverState, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|index| page.rows.get(index))
                    .map(|row| flow_row(row, &shown, writing, cx))
                    .collect::<Vec<_>>()
            },
        ),
    )
    .size_full();
    panel.child(
        div()
            .h(sp(HEIGHT * count as f32).min(max_height))
            .child(list),
    )
}

fn flow_row(
    row: &FlowRow,
    shown: &Rc<DisplayedFlows>,
    writing: bool,
    cx: &mut Context<PopoverState>,
) -> AnyElement {
    let p = current_palette(cx);
    let id = row.id;
    let mut tip = format!(
        "View in graph\nFrom {}\nTo {}\n{}\n{}",
        row.from, row.to, row.source, row.locator
    );
    if let Some(condition) = &row.condition {
        tip.push_str(&format!("\nCondition: {condition}"));
    }
    let filename = row.source.rsplit(['/', '\\']).next().unwrap_or(&row.source);
    let evidence = format!("{filename} · {}", row.locator);
    let endpoint = |value: &str, address: &crate::system_graph::model::Endpoint| {
        let suffix = format!(" ({}#{})", address.instance, address.contact);
        let caption = value.strip_suffix(suffix.as_str()).unwrap_or(value);
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_ellipsis_middle()
            .child(caption.to_owned())
    };
    let open = shown.clone();
    let accept = shown.clone();
    let target = format!("system-view-source-flow-{id}");
    let approve = format!("system-accept-source-flow-{id}");
    div()
        .w_full()
        .h(sp(HEIGHT))
        .flex()
        .items_center()
        .gap(sp(5.))
        .child(
            div()
                .id(SharedString::from(target.clone()))
                .debug_selector(move || target.clone())
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .justify_center()
                .px(sp(4.))
                .cursor_pointer()
                .hover(|el| el.bg(p.surface_hover))
                .tooltip(ui::Tooltip::text(tip))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(sp(4.))
                        .text_size(sp(12.))
                        .child(endpoint(&row.from, &row.from_endpoint))
                        .child("→")
                        .child(endpoint(&row.to, &row.to_endpoint)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(sp(5.))
                        .text_size(sp(10.))
                        .text_color(p.text_dim)
                        .child(div().flex_1().min_w_0().truncate().child(evidence))
                        .when(row.condition.is_some(), |line| line.child("Conditional"))
                        .child(div().flex_none().child("View in graph ↗")),
                )
                .on_click(cx.listener(move |state: &mut PopoverState, _, window, cx| {
                    let opened = open
                        .owner
                        .update(cx, |view, cx| {
                            let result = view.open_proposed_flow(
                                &open.key,
                                open.digest.as_deref(),
                                &open.flows,
                                id,
                                cx,
                            );
                            let opened = result.is_ok();
                            view.report_refusal(result, cx);
                            opened
                        })
                        .log_err()
                        .unwrap_or(false);
                    if opened {
                        state.dismiss(window, cx);
                    }
                })),
        )
        .child(
            Button::new(SharedString::from(approve.clone()))
                .debug_selector(move || approve.clone())
                .xsmall()
                .label("Accept")
                .disabled(writing)
                .tooltip("Accept the evidence for this flow")
                .on_click(cx.listener(move |_: &mut PopoverState, _, _, cx| {
                    cx.stop_propagation();
                    accept
                        .owner
                        .update(cx, |view, cx| {
                            let result = view.accept_one_flow(
                                &accept.key,
                                accept.digest.as_deref(),
                                &accept.flows,
                                id,
                                cx,
                            );
                            view.report_refusal(result, cx);
                        })
                        .log_err();
                })),
        )
        .into_any_element()
}
