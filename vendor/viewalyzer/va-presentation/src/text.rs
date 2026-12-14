// SPDX-License-Identifier: GPL-3.0-or-later
use gpui::*;

/// Shape + paint one line of monospace text at `origin` (top-left).
pub fn paint_text(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    origin: Point<Pixels>,
    size: Pixels,
    color: Rgba,
    bold: bool,
) -> Pixels {
    let mut font = font("Consolas");
    if bold {
        font.weight = FontWeight::BOLD;
    }
    let run = TextRun {
        len: text.len(),
        font,
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line =
        window
            .text_system()
            .shape_line(SharedString::from(text.to_string()), size, &[run], None);
    let width = line.width;
    let _ = line.paint(origin, size * 1.3, TextAlign::Left, None, window, cx);
    width
}
