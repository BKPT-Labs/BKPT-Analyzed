// SPDX-License-Identifier: GPL-3.0-or-later
//! ViewAlyzer toolbar faces. Hosts bind these controls to their own window and capture session.
use crate::{
    icon,
    theme::{alpha, sp, Palette},
};
use gpui::{prelude::*, *};

pub fn card(
    id: impl Into<ElementId>,
    title: &'static str,
    glyph: &'static str,
    active: bool,
    labels: bool,
    update_badge: bool,
    p: &Palette,
) -> Stateful<Div> {
    let p = *p;
    // Match the orange used by the ViewAlyzer banner asset.
    let update_color = rgb(0xFF7800);
    let col = if update_badge {
        rgb(0x171B22)
    } else if active {
        p.accent_blue
    } else {
        p.text_muted
    };

    div()
        .id(id)
        .relative()
        .h(sp(if labels { 35. } else { 28. }))
        .map(|d| {
            if labels {
                d.min_w(sp(34.)).max_w(sp(68.)).px(sp(5.))
            } else {
                d.w(sp(if update_badge { 48. } else { 28. }))
            }
        })
        .flex_shrink_0()
        .rounded(sp(5.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(active && !update_badge, |d| {
            d.bg(p.card_active_bg)
                .border_1()
                .border_color(alpha(p.card_active_border, 0.55))
        })
        .hover(move |d| {
            d.bg(if update_badge {
                rgb(0xFF8C24)
            } else {
                alpha(p.card_bg, 0.75)
            })
        })
        .when(update_badge, |d| d.bg(update_color))
        .child(
            div()
                .flex()
                .items_center()
                .gap(sp(4.))
                .child(icon(glyph, if labels { 14. } else { 16. }, col))
                .when(update_badge, |d| {
                    d.child(crate::update_badge(&p, false))
                }),
        )
        .when(labels, |d| {
            d.child(
                div()
                    .mt(sp(1.))
                    .text_size(sp(8.5))
                    .line_height(sp(10.))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_color(alpha(col, 0.92))
                    .child(title),
            )
        })
}

pub fn capsule(width: f32, recording: bool, p: &Palette) -> Stateful<Div> {
    div()
        .id("capsule")
        .w(sp(width))
        .h_full()
        .flex_shrink_0()
        .my(sp(1.))
        .flex()
        .items_center()
        .rounded(sp(6.))
        .bg(if recording {
            alpha(p.accent_red, 0.10)
        } else {
            p.input_bg
        })
        .border_1()
        .border_color(if recording {
            alpha(p.accent_red, 0.55)
        } else {
            alpha(p.input_border, 0.82)
        })
}

pub fn record_button(
    status: SharedString,
    recording: bool,
    emphasized: bool,
    show_dot: bool,
    status_col: Rgba,
    p: &Palette,
) -> Stateful<Div> {
    div()
        .id("capsule-status")
        .flex_1()
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .gap(sp(5.))
        .cursor_pointer()
        .text_size(sp(if recording { 10.5 } else { 9. }))
        .font_weight(FontWeight::BOLD)
        .text_color(if emphasized {
            p.text_primary
        } else {
            p.text_secondary
        })
        .when(show_dot, |d| {
            d.child(div().size(sp(7.)).rounded(sp(4.)).bg(status_col))
        })
        .child(status)
}
