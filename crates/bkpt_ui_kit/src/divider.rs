// SPDX-License-Identifier: GPL-3.0-or-later
//! Flush boundaries and narrow pane gutters share a wider overlapping resize target.
use crate::theme::{alpha, sp, Palette, PANE_GAP, SPLIT_W};
use gpui::{prelude::*, *};

pub fn divider<T: 'static>(
    id: impl Into<ElementId>,
    vertical: bool,
    payload: T,
    p: &Palette,
) -> Div {
    boundary(id, None, vertical, payload, p, px(1.), true)
}

/// A flush divider whose handle is also an automation selector.
pub fn divider_with_selector<T: 'static>(
    id: impl Into<ElementId>,
    selector: Option<String>,
    vertical: bool,
    payload: T,
    p: &Palette,
) -> Div {
    boundary(id, selector, vertical, payload, p, px(1.), true)
}

/// A minimal gap between bordered panes, retaining the full resize hit area.
pub fn gutter<T: 'static>(
    id: impl Into<ElementId>,
    vertical: bool,
    payload: T,
    p: &Palette,
) -> Div {
    boundary(id, None, vertical, payload, p, sp(PANE_GAP), false)
}

pub fn gutter_with_gap<T: 'static>(
    id: impl Into<ElementId>,
    vertical: bool,
    payload: T,
    p: &Palette,
    gap: Pixels,
) -> Div {
    boundary(id, None, vertical, payload, p, gap, false)
}

fn boundary<T: 'static>(
    id: impl Into<ElementId>,
    selector: Option<String>,
    vertical: bool,
    payload: T,
    p: &Palette,
    width: Pixels,
    line: bool,
) -> Div {
    let p = *p;
    let overhang = (sp(SPLIT_W) - width) / 2.;
    let handle = div()
        .id(id)
        .when_some(selector, |handle, selector| {
            handle.debug_selector(move || selector)
        })
        .absolute()
        .flex()
        .items_center()
        .justify_center()
        .group("pane-divider")
        .when(vertical, |d| {
            d.left(-overhang)
                .top_0()
                .w(sp(SPLIT_W))
                .h_full()
                .cursor_col_resize()
        })
        .when(!vertical, |d| {
            d.top(-overhang)
                .left_0()
                .h(sp(SPLIT_W))
                .w_full()
                .cursor_row_resize()
        })
        .child(
            div()
                .bg(if line { p.border } else { alpha(p.border, 0.) })
                .when(vertical, |d| d.w(px(1.)).h_full())
                .when(!vertical, |d| d.h(px(1.)).w_full())
                .group_hover("pane-divider", move |s| s.bg(p.border_strong)),
        )
        .on_drag(payload, |_, _, _, cx| cx.new(|_| EmptyView));
    div()
        .relative()
        .flex_shrink_0()
        .when(vertical, |d| d.w(width).h_full())
        .when(!vertical, |d| d.h(width).w_full())
        // Paint above adjacent panes so their content cannot swallow the hit area.
        .child(deferred(handle))
}
