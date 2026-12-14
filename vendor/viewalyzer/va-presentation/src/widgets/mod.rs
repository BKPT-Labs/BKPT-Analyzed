// SPDX-License-Identifier: GPL-3.0-or-later
use gpui::{prelude::*, *};
use crate::theme::{alpha, sp, Palette};
pub mod text_input;

/// Two-state toggle pill (28x14) with the live "toggle accent" fill when on.
pub fn toggle(id: impl Into<ElementId>, on: bool, p: &Palette) -> Stateful<Div> {
    let p = *p;
    let on_col = alpha(rgb(0x0083FF), 0.65);
    div()
        .id(id)
        .w(sp(28.))
        .h(sp(14.))
        .flex_shrink_0()
        .rounded(sp(7.))
        .bg(if on { on_col } else { p.toggle_off })
        .flex()
        .items_center()
        .when(on, |d| d.justify_end())
        .px(sp(2.))
        .cursor_pointer()
        .child(div().size(sp(10.)).rounded(sp(5.)).bg(p.toggle_thumb))
}

/// Compact filter/scope chip: a rounded RECTANGLE, not an oval (house
/// style). Card fill, highlighted border when active. Callers add children
/// (dot, label, count) and behavior (cursor, hover, on_click).
pub fn pill(id: impl Into<ElementId>, active: bool, p: &Palette) -> Stateful<Div> {
    let p = *p;
    div()
        .id(id)
        .h(sp(18.))
        .px(sp(7.))
        .flex()
        .items_center()
        .gap(sp(5.))
        .rounded(sp(3.))
        .border_1()
        .border_color(if active {
            p.card_active_border
        } else {
            p.card_border
        })
        .bg(if active { p.card_active_bg } else { p.card_bg })
        .text_size(sp(9.))
}

/// The popup list for a dropdown; render inside `deferred(anchored()...)`.
pub fn dropdown_menu<F>(items: &[&'static str], current: &str, p: &Palette, mut on_pick: F) -> Div
where
    F: FnMut(&'static str) -> Stateful<Div>,
{
    let p = *p;
    div()
        .flex()
        .flex_col()
        .min_w(sp(110.))
        .py(sp(3.))
        .rounded(sp(4.))
        .bg(p.card_bg)
        .border_1()
        .border_color(p.card_active_border)
        .shadow_md()
        .children(items.iter().map(|it| {
            let selected = *it == current;
            on_pick(it)
                .h(sp(20.))
                .px(sp(8.))
                .flex()
                .items_center()
                .gap(sp(6.))
                .cursor_pointer()
                .hover(|d| d.bg(alpha(p.accent_blue, 0.15)))
                .text_size(sp(9.5))
                .text_color(if selected {
                    p.accent_blue
                } else {
                    p.text_primary
                })
                .child(
                    div()
                        .size(sp(4.))
                        .rounded(sp(2.))
                        .when(selected, |d| d.bg(p.accent_blue)),
                )
                .child(*it)
        }))
}

/// Small themed tooltip bubble; the caller anchors it (e.g. above a button).
pub fn tip_bubble(text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .px(sp(6.))
        .py(sp(3.))
        .rounded(sp(3.))
        .bg(p.card_bg)
        .border_1()
        .border_color(p.card_active_border)
        .shadow_md()
        .text_size(sp(9.5))
        .text_color(p.text_primary)
        .whitespace_nowrap()
        .child(text.into())
}
