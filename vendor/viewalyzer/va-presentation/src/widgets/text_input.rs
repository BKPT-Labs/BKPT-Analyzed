// SPDX-License-Identifier: GPL-3.0-or-later
//! Single-line text field for the sidebar settings rows.
//!
//! Written against the gpui API only (Window::handle_input + EntityInputHandler
//! for platform text input / IME, ShapedLine for layout and hit-testing). Model:
//! a byte-offset caret (`head`) and selection `anchor`; the selection is the
//! range between them, empty when equal. Editing goes through one function,
//! `splice`, so every path (typing, paste, IME, delete) stays consistent and
//! notifies the owner the same way.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::*;

use crate::theme::{alpha, current_palette, sp};
use crate::{MONO_FONT, UI_FONT};

/// Nothing to bind: keys are handled on the element itself. Kept so the
/// call site in main.rs does not need to change.
pub fn bind_keys(_cx: &mut App) {}

/// Layout of the last paint, shared with event handlers for hit-testing.
#[derive(Default)]
struct PaintCache {
    line: Option<ShapedLine>,
    /// x of the text origin in window coordinates (after scroll)
    text_x: f32,
    /// scroll offset applied to keep the caret visible
    scroll: f32,
    bounds: Option<Bounds<Pixels>>,
}

pub struct TextInput {
    text: String,
    placeholder: SharedString,
    /// caret position (byte offset, always on a char boundary)
    head: usize,
    /// other end of the selection (byte offset)
    anchor: usize,
    /// IME composition range (byte offsets), if composing
    marked: Option<Range<usize>>,
    focus: FocusHandle,
    on_change: Option<Rc<dyn Fn(&str, &mut Window, &mut App)>>,
    on_submit: Option<Rc<dyn Fn(&str, &mut Window, &mut App)>>,
    cache: Rc<RefCell<PaintCache>>,
    /// monospace rendering (addresses, hex)
    pub mono: bool,
}

impl TextInput {
    pub fn new(
        cx: &mut Context<Self>,
        content: impl Into<SharedString>,
        placeholder: impl Into<SharedString>,
    ) -> Self {
        let text: String = content.into().to_string();
        let len = text.len();
        Self {
            text,
            placeholder: placeholder.into(),
            head: len,
            anchor: len,
            marked: None,
            focus: cx.focus_handle(),
            on_change: None,
            on_submit: None,
            cache: Rc::new(RefCell::new(PaintCache::default())),
            mono: false,
        }
    }

    /// Called on Enter with the current text.
    pub fn on_submit(mut self, f: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_submit = Some(Rc::new(f));
        self
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub fn on_change(mut self, f: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Programmatic replace (settings loaded from a file); caret goes to the end.
    pub fn set_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.text = text.into().to_string();
        self.head = self.text.len();
        self.anchor = self.head;
        self.marked = None;
        cx.notify();
    }

    // ---------------------------------------------------------------- model helpers

    fn selection(&self) -> Range<usize> {
        self.head.min(self.anchor)..self.head.max(self.anchor)
    }

    fn clamp_boundary(&self, mut i: usize) -> usize {
        i = i.min(self.text.len());
        while i > 0 && !self.text.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    fn prev_boundary(&self, i: usize) -> usize {
        if i == 0 {
            return 0;
        }
        let mut j = i - 1;
        while j > 0 && !self.text.is_char_boundary(j) {
            j -= 1;
        }
        j
    }

    fn next_boundary(&self, i: usize) -> usize {
        if i >= self.text.len() {
            return self.text.len();
        }
        let mut j = i + 1;
        while j < self.text.len() && !self.text.is_char_boundary(j) {
            j += 1;
        }
        j
    }

    /// The single edit primitive: replace `range` with `insert`, place the caret
    /// after the inserted text, clear any composition, notify.
    fn splice(
        &mut self,
        range: Range<usize>,
        insert: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let a = self.clamp_boundary(range.start);
        let b = self.clamp_boundary(range.end).max(a);
        self.text.replace_range(a..b, insert);
        self.head = a + insert.len();
        self.anchor = self.head;
        self.marked = None;
        if let Some(cb) = self.on_change.clone() {
            cb(&self.text, window, cx);
        }
        cx.notify();
    }

    fn move_head(&mut self, to: usize, extend: bool, cx: &mut Context<Self>) {
        self.head = self.clamp_boundary(to);
        if !extend {
            self.anchor = self.head;
        }
        cx.notify();
    }

    fn utf16_to_byte(&self, u16_off: usize) -> usize {
        let mut units = 0usize;
        for (i, ch) in self.text.char_indices() {
            if units >= u16_off {
                return i;
            }
            units += ch.len_utf16();
        }
        self.text.len()
    }

    fn byte_to_utf16(&self, byte_off: usize) -> usize {
        self.text[..self.clamp_boundary(byte_off)]
            .chars()
            .map(|c| c.len_utf16())
            .sum()
    }

    /// Byte offset under window x, from the last paint's layout.
    fn index_at_x(&self, x: Pixels) -> usize {
        let c = self.cache.borrow();
        match &c.line {
            Some(line) => {
                let local = px(f32::from(x) - c.text_x);
                self.clamp_boundary(line.closest_index_for_x(local))
            }
            None => self.text.len(),
        }
    }

    // ---------------------------------------------------------------- events

    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let m = k.modifiers;
        let shortcut = m.control || m.platform;
        let extend = m.shift;
        let sel = self.selection();
        match k.key.as_str() {
            "left" => {
                let to = if !extend && !sel.is_empty() {
                    sel.start
                } else {
                    self.prev_boundary(self.head)
                };
                self.move_head(if m.alt || shortcut { 0 } else { to }, extend, cx);
            }
            "right" => {
                let to = if !extend && !sel.is_empty() {
                    sel.end
                } else {
                    self.next_boundary(self.head)
                };
                self.move_head(
                    if m.alt || shortcut {
                        self.text.len()
                    } else {
                        to
                    },
                    extend,
                    cx,
                );
            }
            "home" | "up" => self.move_head(0, extend, cx),
            "end" | "down" => self.move_head(self.text.len(), extend, cx),
            "backspace" => {
                if !sel.is_empty() {
                    self.splice(sel, "", window, cx);
                } else if self.head > 0 {
                    let p = self.prev_boundary(self.head);
                    self.splice(p..self.head, "", window, cx);
                }
            }
            "delete" => {
                if !sel.is_empty() {
                    self.splice(sel, "", window, cx);
                } else if self.head < self.text.len() {
                    let n = self.next_boundary(self.head);
                    self.splice(self.head..n, "", window, cx);
                }
            }
            "a" if shortcut => {
                self.anchor = 0;
                self.head = self.text.len();
                cx.notify();
            }
            "c" if shortcut => {
                if !sel.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(self.text[sel].to_string()));
                }
            }
            "x" if shortcut => {
                if !sel.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        self.text[sel.clone()].to_string(),
                    ));
                    self.splice(sel, "", window, cx);
                }
            }
            "v" if shortcut => {
                if let Some(item) = cx.read_from_clipboard() {
                    if let Some(t) = item.text() {
                        let one_line: String =
                            t.chars().filter(|c| *c != '\n' && *c != '\r').collect();
                        self.splice(sel, &one_line, window, cx);
                    }
                }
            }
            "enter" => {
                if let Some(cb) = self.on_submit.clone() {
                    let text = self.text.clone();
                    cb(&text, window, cx);
                }
            }
            "escape" => {
                self.anchor = self.head;
                cx.notify();
            }
            _ => return, // let the platform input path deliver typed characters
        }
        cx.stop_propagation();
    }

    fn on_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.button != MouseButton::Left {
            return;
        }
        if !self.focus.is_focused(window) {
            self.focus.focus(window, cx);
        }
        let idx = self.index_at_x(e.position.x);
        if e.click_count >= 2 {
            self.anchor = 0;
            self.head = self.text.len();
        } else {
            self.head = idx;
            if !e.modifiers.shift {
                self.anchor = idx;
            }
        }
        cx.notify();
    }

    fn on_mouse_move(&mut self, e: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if e.pressed_button == Some(MouseButton::Left) && self.focus.is_focused(_window) {
            let idx = self.index_at_x(e.position.x);
            if idx != self.head {
                self.head = idx;
                cx.notify();
            }
        }
    }
}

// ---------------------------------------------------------------- platform text input (typing, IME)

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let a = self.utf16_to_byte(range.start);
        let b = self.utf16_to_byte(range.end);
        *adjusted = Some(self.byte_to_utf16(a)..self.byte_to_utf16(b));
        Some(self.text[a..b].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled: bool,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let sel = self.selection();
        Some(UTF16Selection {
            range: self.byte_to_utf16(sel.start)..self.byte_to_utf16(sel.end),
            reversed: self.head < self.anchor,
        })
    }

    fn marked_text_range(&self, _w: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|r| self.byte_to_utf16(r.start)..self.byte_to_utf16(r.end))
    }

    fn unmark_text(&mut self, _w: &mut Window, _cx: &mut Context<Self>) {
        self.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match range {
            Some(r) => self.utf16_to_byte(r.start)..self.utf16_to_byte(r.end),
            None => self.marked.clone().unwrap_or_else(|| self.selection()),
        };
        self.splice(target, text, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match range {
            Some(r) => self.utf16_to_byte(r.start)..self.utf16_to_byte(r.end),
            None => self.marked.clone().unwrap_or_else(|| self.selection()),
        };
        let start = self.clamp_boundary(target.start);
        self.splice(target, new_text, window, cx);
        let end = start + new_text.len();
        self.marked = Some(start..end);
        match new_selected {
            Some(r) => {
                // relative to the marked text, in UTF-16 units
                let marked_prefix = &self.text[start..end];
                let to_byte = |u: usize| -> usize {
                    let mut units = 0;
                    for (i, ch) in marked_prefix.char_indices() {
                        if units >= u {
                            return start + i;
                        }
                        units += ch.len_utf16();
                    }
                    end
                };
                self.anchor = to_byte(r.start);
                self.head = to_byte(r.end);
            }
            None => {
                self.anchor = end;
                self.head = end;
            }
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let c = self.cache.borrow();
        let line = c.line.as_ref()?;
        let a = self.utf16_to_byte(range_utf16.start);
        let b = self.utf16_to_byte(range_utf16.end);
        let x0 = c.text_x + f32::from(line.x_for_index(a));
        let x1 = c.text_x + f32::from(line.x_for_index(b));
        Some(Bounds::new(
            point(px(x0), element_bounds.origin.y),
            size(px((x1 - x0).max(1.0)), element_bounds.size.height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let c = self.cache.borrow();
        let b = c.bounds?;
        if !b.contains(&point) {
            return None;
        }
        drop(c);
        let idx = self.index_at_x(point.x);
        Some(self.byte_to_utf16(idx))
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

// ---------------------------------------------------------------- rendering

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = current_palette(cx);
        let focused = self.focus.is_focused(window);
        let text = self.text.clone();
        let placeholder = self.placeholder.clone();
        let sel = self.selection();
        let head = self.head;
        let marked = self.marked.clone();
        let cache = self.cache.clone();
        let view = cx.entity().clone();
        let focus = self.focus.clone();
        let font_family: &'static str = if self.mono { MONO_FONT } else { UI_FONT };
        let font_size = sp(10.5);
        let pad_x = f32::from(sp(6.));

        let cache_pre = cache.clone();
        let field = canvas(
            move |bounds, _, _| {
                cache_pre.borrow_mut().bounds = Some(bounds);
            },
            move |bounds, _, window, cx| {
                let x0 = f32::from(bounds.origin.x);
                let y0 = f32::from(bounds.origin.y);
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let line_h = font_size * 1.4;
                let text_y = y0 + (h - f32::from(line_h)) * 0.5;

                // shape: real text, or the placeholder in muted colour
                let (shown, color) = if text.is_empty() {
                    (placeholder.to_string(), alpha(p.text_muted, 0.8))
                } else {
                    (text.clone(), p.text_primary)
                };
                let run = TextRun {
                    len: shown.len(),
                    font: font(font_family),
                    color: color.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(
                    SharedString::from(shown.clone()),
                    font_size,
                    &[run],
                    None,
                );

                // horizontal scroll so the caret stays inside the box
                let avail = (w - 2.0 * pad_x).max(1.0);
                let caret_x = if text.is_empty() {
                    0.0
                } else {
                    f32::from(line.x_for_index(head))
                };
                let mut scroll = cache.borrow().scroll;
                if caret_x - scroll > avail {
                    scroll = caret_x - avail;
                }
                if caret_x - scroll < 0.0 {
                    scroll = caret_x;
                }
                let total = f32::from(line.width);
                if total <= avail {
                    scroll = 0.0;
                }
                let text_x = x0 + pad_x - scroll;

                // clip to the box, paint selection, text, composition underline, caret
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    if !text.is_empty() && !sel.is_empty() {
                        let sx0 = text_x + f32::from(line.x_for_index(sel.start));
                        let sx1 = text_x + f32::from(line.x_for_index(sel.end));
                        window.paint_quad(fill(
                            Bounds::new(point(px(sx0), px(text_y)), size(px(sx1 - sx0), line_h)),
                            alpha(p.accent_blue, 0.35),
                        ));
                    }
                    let _ = line.paint(point(px(text_x), px(text_y)), line_h, TextAlign::Left, None, window, cx);
                    if let Some(m) = &marked {
                        if !text.is_empty() {
                            let mx0 = text_x + f32::from(line.x_for_index(m.start));
                            let mx1 = text_x + f32::from(line.x_for_index(m.end));
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(px(mx0), px(text_y + f32::from(line_h) - 2.0)),
                                    size(px(mx1 - mx0), px(1.0)),
                                ),
                                p.accent_blue,
                            ));
                        }
                    }
                    if focused {
                        let cx_ = text_x + caret_x;
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(cx_), px(text_y + 1.0)),
                                size(px(1.0), line_h - px(2.0)),
                            ),
                            p.text_title,
                        ));
                    }
                });

                {
                    let mut c = cache.borrow_mut();
                    c.line = Some(line);
                    c.text_x = text_x;
                    c.scroll = scroll;
                    c.bounds = Some(bounds);
                }
                // typed characters / IME arrive through this handler while focused
                window.handle_input(&focus, ElementInputHandler::new(bounds, view.clone()), cx);
            },
        )
        .size_full();

        div()
            .id("va-text-input")
            .track_focus(&self.focus)
            .h(sp(22.))
            .w_full()
            .min_w_0()
            .rounded(sp(3.))
            .bg(p.input_bg)
            .border_1()
            .border_color(if focused {
                p.accent_blue
            } else {
                p.input_border
            })
            .cursor_text()
            .overflow_hidden()
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(field)
    }
}
