// SPDX-License-Identifier: GPL-3.0-or-later
//! Tinted vector icons. Every icon is a 24x24 Lucide-style SVG under assets/icons,
//! rendered by gpui as an alpha mask and coloured with `text_color`.

use crate::theme::{sp, Palette};
use gpui::prelude::*;
use gpui::*;

/// A square icon of `size` px tinted `color`.
pub fn icon(name: &'static str, size: f32, color: impl Into<Hsla>) -> Svg {
    svg()
        .path(SharedString::from(format!("va/icons/{name}.svg")))
        .size(sp(size))
        .flex_shrink_0()
        .text_color(color)
}

/// A high-contrast update indicator shared by the toolbar and settings header.
pub fn update_badge(p: &Palette, label: bool) -> impl IntoElement {
    div()
        .h(sp(19.))
        .min_w(sp(19.))
        .px(sp(if label { 5. } else { 2. }))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .gap(sp(4.))
        .rounded(sp(3.))
        .border_1()
        .border_color(p.pane_header_bg)
        .bg(p.accent_amber)
        .text_color(rgb(0x171B22))
        .text_size(sp(9.))
        .font_weight(FontWeight::BOLD)
        .child(icon("download", 13., rgb(0x171B22)))
        .when(label, |d| d.child("UPDATE"))
}

/// Compact drag preview shared by dock tabs and Timeline lanes.
pub fn drag_label(title: SharedString, name: &'static str, p: Palette, font: &'static str) -> Div {
    div()
        .h(sp(22.))
        .px(sp(8.))
        .flex()
        .items_center()
        .gap(sp(6.))
        .rounded(sp(4.))
        .bg(p.card_active_bg)
        .border_1()
        .border_color(p.accent_blue)
        .text_size(sp(10.))
        .text_color(p.text_title)
        .font_family(font)
        .child(icon(name, 12., p.accent_blue))
        .child(title)
}
