// SPDX-License-Identifier: GPL-3.0-or-later
use bkpt_system_graph::diagram::Kind;
use gpui::{prelude::*, *};
use gpui_component::button::{Button, ButtonCustomVariant, ButtonVariants};
use va_gpui_kit::theme::{MONO_FONT, Palette, current_palette, sp};

fn variant(cx: &App, color: Rgba, foreground: Rgba, border: Rgba, hover: Rgba) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .color(color.into())
        .foreground(foreground.into())
        .border(border.into())
        .hover(hover.into())
        .active(hover.into())
}

fn control_radius(pane_radius: f32) -> Pixels {
    sp(pane_radius / 3.)
}

fn clear(p: &Palette) -> Rgba {
    Rgba { a: 0., ..p.surface }
}

/// A quiet button of the graph view: no fill, the theme's border, and the
/// corner radius derived from the pane's Styling setting.
pub(super) fn quiet(button: Button, radius: f32, cx: &App) -> Button {
    let p = current_palette(cx);
    button
        .custom(variant(cx, clear(&p), p.text, p.border_faint, p.surface_hover))
        .rounded(control_radius(radius))
}

/// A toggle that is on: a tint of the surface, never a bright fill.
pub(super) fn tinted(button: Button, radius: f32, cx: &App) -> Button {
    let p = current_palette(cx);
    button
        .custom(variant(cx, p.surface_hover, p.text, p.border, p.surface_hover))
        .rounded(control_radius(radius))
}

/// A mode toggle of the top bar that is on: the accent's tint and ink, so
/// it reads as on beside the quiet buttons around it.
pub(super) fn engaged(button: Button, radius: f32, cx: &App) -> Button {
    let p = current_palette(cx);
    button
        .custom(variant(cx, p.accent_soft, p.accent, p.accent_line, p.accent_soft))
        .rounded(control_radius(radius))
}

/// The relative luminance of a colour, as contrast ratios are measured.
fn luminance(color: Rgba) -> f32 {
    let channel = |value: f32| {
        if value <= 0.039_28 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
}

pub(super) fn contrast(first: Rgba, second: Rgba) -> f32 {
    let (first, second) = (luminance(first), luminance(second));
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

/// Whichever of the two inks reads better on `fill`.
pub(super) fn ink_on(fill: Rgba, one: Rgba, other: Rgba) -> Rgba {
    if contrast(fill, one) >= contrast(fill, other) { one } else { other }
}

/// `color` moved a share of the way toward `toward`, for a hover state.
fn mixed(color: Rgba, toward: Rgba, share: f32) -> Rgba {
    let mix = |from: f32, to: f32| from + (to - from) * share;
    Rgba { r: mix(color.r, toward.r), g: mix(color.g, toward.g), b: mix(color.b, toward.b), a: color.a }
}

/// The one primary action of a context, such as Accept all: the theme's
/// warning colour, with the ink that reads best on it, light or dark.
pub(super) fn amber(button: Button, radius: f32, cx: &App) -> Button {
    let p = current_palette(cx);
    let ink = ink_on(p.warn, p.bg, p.text);
    let hover = mixed(p.warn, ink, 0.15);
    button
        .custom(variant(cx, p.warn, ink, p.warn, hover))
        .rounded(control_radius(radius))
}

/// Something waits for review: amber text and border on an amber tint.
pub(super) fn amber_outline(button: Button, radius: f32, cx: &App) -> Button {
    let p = current_palette(cx);
    button
        .custom(variant(cx, p.warn_soft, p.warn, p.warn, p.warn_soft))
        .rounded(control_radius(radius))
}

/// The accent of the diagrams somebody drew, which nothing else in the graph
/// has.
pub(super) fn drawing_ink(p: Palette) -> Rgba {
    p.syn_kw
}

pub(super) fn drawing_icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Flow => "icons/bkpt_flow_diagram.svg",
        Kind::State => "icons/bkpt_state_diagram.svg",
    }
}

/// One bordered group of toggles; the active segment is tinted. Each
/// button keeps its own id, selector and click handler.
pub(crate) fn segmented(id: &'static str, segments: Vec<(Button, bool)>, radius: f32, cx: &App) -> Stateful<Div> {
    let p = current_palette(cx);
    let mut group = div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_none()
        .items_center()
        .border_1()
        .border_color(p.border_faint)
        .rounded(control_radius(radius))
        .overflow_hidden();
    for (index, (button, active)) in segments.into_iter().enumerate() {
        let fill = if active { p.surface_hover } else { clear(&p) };
        let ink = if active { p.text } else { p.text_dim };
        let button = button
            .custom(variant(cx, fill, ink, clear(&p), p.surface_hover))
            .rounded(px(0.));
        group = group.when(index > 0, |group| group.child(div().w(px(1.)).h(sp(18.)).bg(p.border_faint))).child(button);
    }
    group
}

/// A section label: small capitals in the mono font, dim.
pub(super) fn section_label(text: impl Into<SharedString>, p: Palette) -> Div {
    let text: SharedString = text.into();
    div()
        .font_family(MONO_FONT)
        .text_size(sp(10.5))
        .text_color(p.text_dim)
        .child(SharedString::from(text.to_uppercase()))
}

#[cfg(test)]
mod tests {
    use super::ink_on;
    use gpui::Rgba;

    fn rgb(r: f32, g: f32, b: f32) -> Rgba {
        Rgba { r, g, b, a: 1. }
    }

    #[test]
    fn the_ink_on_amber_is_whichever_reads_better() {
        let (dark, light) = (rgb(0.07, 0.07, 0.07), rgb(0.96, 0.96, 0.96));
        let amber = rgb(0.91, 0.71, 0.35);
        assert_eq!(ink_on(amber, light, dark), dark, "a light amber takes dark ink, as a light theme's text");
        let deep_amber = rgb(0.55, 0.33, 0.0);
        assert_eq!(ink_on(deep_amber, light, dark), light);
    }
}
