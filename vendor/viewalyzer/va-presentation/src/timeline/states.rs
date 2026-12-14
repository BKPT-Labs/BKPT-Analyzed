// SPDX-License-Identifier: GPL-3.0-or-later
use crate::theme::{alpha, sp, Palette};
use gpui::*;
pub fn state_colour(p: &Palette, state: u8) -> Rgba {
    match state {
        1 => p.accent_amber,
        3 => p.accent_red,
        4 => p.accent_blue,
        _ => p.text_muted,
    }
}

/// Full-height state spans stay quieter than solid CPU execution bars.
/// Labels appear only when the visible span has enough room for the text.
pub fn paint_state(
    window: &mut Window,
    cx: &mut App,
    p: &Palette,
    bounds: Bounds<Pixels>,
    state: u8,
) {
    let colour = state_colour(p, state);
    window.paint_quad(fill(bounds, alpha(colour, 0.10)));
    if bounds.size.width >= sp(4.) {
        window.paint_quad(outline(bounds, alpha(colour, 0.48), BorderStyle::Dashed));
    }
    // Avoid shaping text for the thousands of tiny spans at overview zoom.
    if bounds.size.width < sp(48.) {
        return;
    }
    let label = match state {
        1 => "ready",
        3 => "blocked",
        4 => "sleeping",
        5 => "suspended",
        _ => return,
    };
    let font_size = sp(9.);
    let run = TextRun {
        len: label.len(),
        font: font("Consolas"),
        color: alpha(colour, 0.85).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(label.into(), font_size, &[run], None);
    if bounds.size.width >= line.width + sp(16.) {
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let _ = line.paint(
                point(
                    bounds.origin.x + (bounds.size.width - line.width) * 0.5,
                    bounds.origin.y + (bounds.size.height - font_size * 1.3) * 0.5,
                ),
                font_size * 1.3,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        });
    }
}
