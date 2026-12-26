// SPDX-License-Identifier: GPL-3.0-or-later
//! The text of a layer that shows one, in the frame of its picture. It is
//! painted the same way inside a card and as the open layer, and only the
//! lines in view are shaped.

use super::super::super::inside::{self, Row, Text};
use super::{
    blocks::Rect,
    nested::{self, Brush},
};
use gpui::*;
use std::sync::Arc;
use theme::{ActiveTheme as _, SyntaxTheme};
use util::ResultExt as _;
use va_gpui_kit::theme::MONO_FONT;

/// The size of its letters and the height of a line, in picture units.
const SIZE: f32 = 11.;
const LINE: f32 = 16.;
/// At least as wide as a letter of any of the fonts it is drawn in.
const LETTER: f32 = SIZE * 0.61;
const PAD: f32 = 14.;
const LEAST_COLUMNS: usize = 60;
/// How many lines high the frame is where there is no text to show.
const EMPTY: f32 = 5.;
/// Smaller letters than this are drawn as bars.
const LEAST: Pixels = px(6.5);
/// The least height a bar takes with the room under it.
const BAR: f32 = 2.;

/// The size of the frame that shows `text`.
pub(super) fn size_of(text: &Text) -> (f32, f32) {
    let columns = text.rows.iter().map(|row| inside::columns(&row.text)).max().unwrap_or(0).max(LEAST_COLUMNS);
    let lines = if text.rows.is_empty() { EMPTY } else { text.rows.len() as f32 };
    (gutter(text) + columns as f32 * LETTER + PAD, lines * LINE + 2. * PAD)
}

/// The room for the line numbers, up to where the text starts.
fn gutter(text: &Text) -> f32 {
    if text.first_line == 0 {
        return PAD;
    }
    let digits = text.last_line().max(1).ilog10() + 1;
    PAD + digits as f32 * LETTER + PAD
}

pub(super) struct Page {
    text: Arc<Text>,
    frame: Rect,
}

/// Paints the words that stand over cards.
pub(super) fn paint_headings(headings: &[(SharedString, Rect)], brush: &Brush, window: &mut Window, cx: &mut App) {
    if brush.zoom() < 0.4 {
        return;
    }
    for (heading, rect) in headings {
        let line = nested::Line { text: heading, size: 11., color: brush.palette.text_dim, strong: false, mono: false, italic: false };
        brush.text(line, brush.point(rect.x, rect.y), brush.length(rect.w), window, cx);
    }
}

impl Page {
    pub(super) fn new(text: Arc<Text>, frame: Rect) -> Self {
        Self { text, frame }
    }

    #[cfg(any(test, feature = "automation"))]
    pub(super) fn text(&self) -> &Text {
        &self.text
    }

    /// The number in its file of the line at the height `y` of the picture.
    pub(super) fn line_at(&self, y: f32) -> Option<u32> {
        let last = self.text.rows.len().checked_sub(1).filter(|_| self.text.first_line > 0)?;
        let row = ((y - self.frame.y - PAD) / LINE).max(0.) as usize;
        Some(self.text.first_line + u32::try_from(row.min(last)).ok()?)
    }

    /// The row the text is about.
    fn marked(&self) -> Option<usize> {
        self.text.marked?.checked_sub(self.text.first_line).map(|row| row as usize)
    }

    /// The rows that `seen` shows a part of.
    fn rows_in(&self, seen: &Rect) -> std::ops::Range<usize> {
        let row = |y: f32| (y - self.frame.y - PAD) / LINE;
        let count = self.text.rows.len();
        let first = (row(seen.y).floor().max(0.) as usize).min(count);
        first..(row(seen.y + seen.h).ceil().max(0.) as usize).clamp(first, count)
    }

    pub(super) fn paint(&self, brush: &Brush, seen: &Rect, window: &mut Window, cx: &mut App) {
        let palette = brush.palette;
        let frame = brush.bounds(self.frame);
        if self.text.rows.is_empty() {
            let line = nested::Line { text: &self.text.instead, size: 12., color: palette.text_dim, strong: false, mono: false, italic: false };
            brush.text_in(line, frame, brush.control(PAD), window, cx);
            return;
        }
        // Letters come in half pixels, and never wider than their room.
        let letters = px((f32::from(brush.length(SIZE)) * 2.).floor() / 2.);
        let (left, top) = (self.frame.x + gutter(&self.text), self.frame.y + PAD);
        let rows = self.rows_in(seen);
        window.with_content_mask(Some(ContentMask { bounds: frame }), |window| {
            if letters < LEAST {
                let every = (BAR / f32::from(brush.length(LINE)).max(f32::EPSILON)).ceil().max(1.) as usize;
                let color = brush.color(Rgba { a: palette.text_faint.a * 0.5, ..palette.text_faint });
                // Always the same rows, so that the picture does not flicker
                // while it moves.
                for at in (rows.start.next_multiple_of(every)..rows.end).step_by(every) {
                    let Some(row) = self.text.rows.get(at) else { continue };
                    if self.marked().is_some_and(|marked| (at..at + every).contains(&marked)) {
                        let rect = Rect { y: top + at as f32 * LINE, h: every as f32 * LINE, ..self.frame };
                        window.paint_quad(fill(brush.bounds(rect), brush.color(palette.accent_soft)));
                    }
                    let indent = row.text.chars().take_while(|character| *character == ' ').count();
                    let columns = inside::columns(row.text.trim_end()).saturating_sub(indent);
                    if columns > 0 {
                        let rect = Rect {
                            x: left + indent as f32 * LETTER,
                            y: top + (at as f32 + 0.25) * LINE,
                            w: columns as f32 * LETTER,
                            h: LINE * 0.5,
                        };
                        let mut bounds = brush.bounds(rect);
                        bounds.size.height = bounds.size.height.max(px(1.));
                        window.paint_quad(fill(bounds, color));
                    }
                }
                return;
            }
            let syntax = cx.theme().syntax().clone();
            let height = brush.length(LINE);
            for at in rows {
                let Some(row) = self.text.rows.get(at) else { continue };
                let y = top + at as f32 * LINE;
                if self.marked() == Some(at) {
                    window.paint_quad(fill(brush.bounds(Rect { y, h: LINE, ..self.frame }), brush.color(palette.accent_soft)));
                }
                if self.text.first_line > 0 {
                    let number = Row { text: (self.text.first_line as usize + at).to_string(), parts: Vec::new() };
                    let number = shape(&number, letters, brush, palette.text_faint, &syntax, window);
                    let from = brush.point(left - PAD, y) - point(number.width(), px(0.));
                    number.paint(from, height, TextAlign::Left, None, window, cx).log_err();
                }
                if !row.text.is_empty() {
                    let line = shape(row, letters, brush, palette.text, &syntax, window);
                    line.paint(brush.point(left, y), height, TextAlign::Left, None, window, cx).log_err();
                }
            }
        });
    }
}

/// Shapes one line, each part in the colour of its style and the others in
/// `ink`.
fn shape(row: &Row, letters: Pixels, brush: &Brush, ink: Rgba, syntax: &SyntaxTheme, window: &Window) -> ShapedLine {
    let font = Font { family: MONO_FONT.into(), ..window.text_style().font() };
    let run = |len: usize, style: Option<usize>| {
        let style = style.and_then(|style| syntax.get(style)).and_then(|style| style.color);
        TextRun {
            len,
            font: font.clone(),
            color: brush.color(style.map_or(ink, Rgba::from)).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }
    };
    let mut runs: Vec<TextRun> = row.parts.iter().map(|(len, style)| run(*len, *style)).collect();
    if runs.is_empty() {
        runs.push(run(row.text.len(), None));
    }
    window.text_system().shape_line(row.text.clone().into(), letters, &runs, None)
}

#[cfg(test)]
mod tests {
    use super::{EMPTY, LETTER, LINE, PAD, Page, Rect, Row, Text, size_of};
    use std::sync::Arc;

    fn page(lines: usize) -> Page {
        let text = Text { first_line: 95, rows: vec![Row { text: "x".repeat(20), parts: Vec::new() }; lines], ..Text::default() };
        let (w, h) = size_of(&text);
        Page::new(Arc::new(text), Rect { x: 100., y: 50., w, h })
    }

    #[test]
    fn only_the_lines_in_view_are_drawn() {
        let page = page(400);
        let seen = |y: f32, h: f32| page.rows_in(&Rect { x: 0., y, w: 10., h });
        assert_eq!(seen(0., 50. + PAD + 3. * LINE), 0..3);
        assert_eq!(seen(50. + PAD + 100.5 * LINE, 2. * LINE), 100..103);
        assert_eq!(seen(50. + PAD + 399.5 * LINE, 500.), 399..400);
        assert_eq!(seen(1e6, 500.), 400..400);
        assert_eq!(seen(-1e6, 500.), 0..0);
    }

    #[test]
    fn a_height_of_the_picture_is_a_line_of_the_file() {
        let page = page(10);
        assert_eq!(page.line_at(50. + PAD + 0.5 * LINE), Some(95));
        assert_eq!(page.line_at(50. + PAD + 9.5 * LINE), Some(104));
        assert_eq!((page.line_at(0.), page.line_at(1e6)), (Some(95), Some(104)), "the first and the last line at most");
        let empty = Page::new(Arc::default(), Rect::default());
        assert_eq!(empty.line_at(10.), None);
    }

    #[test]
    fn the_frame_holds_every_line_with_its_number() {
        let (short, long) = (size_of(&page(1).text), size_of(&page(10).text));
        assert_eq!(short.1, LINE + 2. * PAD);
        assert!((long.0 - short.0 - LETTER).abs() < 0.01, "one digit more");
        assert_eq!(size_of(&Text::default()).1, EMPTY * LINE + 2. * PAD);
        let row = |text: String| Text { first_line: 1, rows: vec![Row { text, parts: Vec::new() }], ..Text::default() };
        let (wide, narrow) = (size_of(&row("\u{4e2d}".repeat(50))), size_of(&row("x".repeat(100))));
        assert_eq!(wide, narrow, "a character as wide as two letters has the room of two");
        let of_no_file = Text { first_line: 0, ..page(1).text().clone() };
        assert!((short.0 - size_of(&of_no_file).0 - 2. * LETTER - PAD).abs() < 0.01, "no numbers");
        assert_eq!(Page::new(Arc::new(of_no_file), Rect::default()).line_at(10.), None);
    }
}
