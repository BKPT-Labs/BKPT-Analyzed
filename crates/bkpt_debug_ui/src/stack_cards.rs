// SPDX-License-Identifier: GPL-3.0-or-later
//! Frame cards and their embedded variable inspector, shared by both hosts.
use crate::{DebugWorkspace, PanelInstance};
use bkpt_debug_model::{InspectionContext, PanelStatus, StackFrame};
use gpui::{prelude::*, *};
use gpui_component::tooltip::Tooltip;
use va_gpui_kit::theme::{sp, Palette, MONO_FONT, R_SM};

impl DebugWorkspace {
    pub(crate) fn stack_cards(
        &self,
        panel: PanelInstance,
        context: &InspectionContext,
        frames: &[StackFrame],
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.active_stack_level(context, frames);
        let role = &context.selection.core_role;
        let show_image = self
            .live
            .setup
            .as_ref()
            .and_then(|s| s.session.core(role))
            .is_some_and(|c| c.images.len() > 1);
        let mut cards = div().flex().flex_col().gap(sp(4.)).child(self.stack_caption(
            role,
            context.selection.saved_context.as_deref(),
            p,
            cx,
        ));
        if frames.is_empty() {
            return cards.child("No stack frames").into_any_element();
        }
        let open = self.live.open_stack_frames.get(&panel.id);
        let raw = open.is_some_and(|open| open.raw_names);
        if frames.iter().any(|frame| frame.presentation.is_some()) {
            cards = cards.child(crate::workspace::button(
                ("stack-names", panel.id.0), if raw { "Show friendly frames" } else { "Show raw frames" }, p,
            ).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(open) = this.live.open_stack_frames.get_mut(&panel.id) {
                    open.raw_names = !open.raw_names;
                    cx.notify();
                }
            })));
        }
        let mut group_end = 0;
        let mut group_expanded = false;
        for (index, frame) in frames.iter().enumerate() {
            if index >= group_end && !raw {
                if let Some(label) = frame.group_label() {
                    let length = frames[index..].iter().take_while(|row| row.group_label() == Some(label)).count();
                    group_end = index + length;
                    let first_level = frame.level;
                    let includes_selected = frames[index..group_end].iter().any(|row| Some(row.level) == selected);
                    group_expanded = open.and_then(|open| open.expanded_groups.get(&first_level).copied())
                        .unwrap_or(includes_selected);
                    let title = format!("{} {label} ({length})", if group_expanded { "▾" } else { "▸" });
                    cards = cards.child(crate::workspace::button(
                        SharedString::from(format!("stack-group-{}-{first_level}", panel.id.0)), title, p,
                    ).on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(open) = this.live.open_stack_frames.get_mut(&panel.id) {
                            open.expanded_groups.insert(first_level, !group_expanded);
                            cx.notify();
                        }
                    })));
                }
            }
            if index < group_end && !group_expanded && selected != Some(frame.level) { continue; }
            let active = selected == Some(frame.level);
            let expanded = self.live.open_stack_frames.get(&panel.id).is_some_and(|s| s.frames.contains(&frame.level));
            let clicked = frame.clone();
            let role = role.clone();
            let header = frame_header(SharedString::from(format!("stack-frame-{}-{}", panel.id.0, frame.level)), frame, show_image, raw, p)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_stack_card(panel.id, role.clone(), clicked.clone(), cx)
                }));
            let mut card = div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .min_w_0()
                .border_1()
                .border_color(p.border)
                .rounded(sp(R_SM))
                .when(active, |card| card.bg(p.surface))
                .child(header);
            if expanded {
                let controls = self.stack_controls(panel.id, Some(frame.level), p, cx);
                let footer = frames
                    .get(index + 1)
                    .map(|next| {
                        let label = if raw { &next.function } else { next.display_name() };
                        format!("Caller {label} · pc {}", frame.address)
                    })
                    .unwrap_or_else(|| format!("pc {}", frame.address));
                card = card
                    .child(controls)
                    .child(self.stack_variables(panel, frame.level, p, cx))
                    .child(
                        div()
                            .px(sp(8.))
                            .py(sp(6.))
                            .text_size(sp(10.))
                            .text_color(p.text_faint)
                            .font_family(MONO_FONT)
                            .child(footer),
                    );
            }
            cards = cards.child(card);
        }
        cards.into_any_element()
    }

    fn stack_variables(
        &self,
        parent: PanelInstance,
        frame: u32,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut rows = div().flex().flex_col().px(sp(8.)).py(sp(4.)).gap(sp(3.));
        let Some(inspector) = self.live.stack_inspectors.get(&(parent.id, frame)) else {
            return rows
                .text_color(p.text_dim)
                .child("Reading…")
                .into_any_element();
        };
        if inspector.root_loaded {
            return self.variable_tree_rows(parent.id, inspector, p, cx);
        }
        match self
            .live
            .snapshot
            .panels
            .get(&inspector.panel)
            .map(|p| p.status())
        {
            Some(PanelStatus::Failed(reason) | PanelStatus::Unavailable(reason)) => {
                rows = rows.text_color(p.text_dim).child(reason.clone());
            }
            _ => rows = rows.text_color(p.text_dim).child("Reading…"),
        }
        rows.into_any_element()
    }
}

pub(crate) fn frame_header(id: SharedString, frame: &StackFrame, show_image: bool, raw: bool, p: &Palette) -> Stateful<Div> {
    let location = frame.source.as_ref().map(bkpt_debug_model::source_label).unwrap_or_else(||frame.address.clone());
    let detail = frame.source.as_ref().map(|source|format!("{}:{}",source.path,source.line)).unwrap_or_else(||frame.address.clone());
    let detail = frame.presentation.as_ref().map_or(detail.clone(), |hint| {
        format!("{detail}\n{}\n{} · {}", frame.function, hint.language, hint.provenance)
    });
    let function = if raw { frame.function.as_str() } else { frame.display_name() };
    let selector = id.clone();
    div().id(id).debug_selector(move ||selector.to_string()).flex().items_center().gap(sp(8.)).px(sp(8.)).py(sp(5.)).min_w_0()
        .cursor_pointer().hover(|style|style.bg(p.surface_hover))
        .tooltip(move |window,cx|Tooltip::new(detail.clone()).build(window,cx))
        .child(div().text_color(p.text_faint).font_family(MONO_FONT).child(format!("#{}",frame.level)))
        .child(div().flex_1().min_w_0().text_ellipsis().overflow_hidden().child(function.to_owned()))
        .when(show_image, |row|row.child(div().text_size(sp(10.)).text_color(p.text_faint).child(frame.image_id.clone().unwrap_or_else(||"Image unknown".into()))))
        .child(div().text_color(p.text_dim).font_family(MONO_FONT).child(location))
}
