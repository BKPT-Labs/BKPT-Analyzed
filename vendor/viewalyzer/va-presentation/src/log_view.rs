// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared System and User log presentation for native hosts.
use crate::{
    applog,
    icon,
    theme::{alpha, sp, Palette},
    MONO_FONT,
};
use gpui::{prelude::*, *};
use std::{cell::RefCell, collections::VecDeque, path::PathBuf};

pub struct LogViewState {
    pub user: bool,
    seen: std::cell::Cell<usize>,
    follow: bool,
    scroll: UniformListScrollHandle,
    wrap: RefCell<LogWrap>,
}
impl Default for LogViewState {
    fn default() -> Self {
        Self {
            user: false,
            seen: Default::default(),
            follow: true,
            scroll: UniformListScrollHandle::new(),
            wrap: Default::default(),
        }
    }
}
pub enum LogFeedback {
    Copied,
    Saved(PathBuf),
    SaveFailed(String),
}
pub trait LogHost: Sized + 'static {
    fn ui(&self) -> &LogViewState;
    fn ui_mut(&mut self) -> &mut LogViewState;
    fn store<'a>(&'a self, cx: &'a App) -> &'a applog::LogStore;
    fn change_store(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut applog::LogStore));
    fn feedback(&mut self, result: LogFeedback, cx: &mut Context<Self>);
    fn save_dir(&self, _: &App) -> PathBuf {
        std::env::current_dir().unwrap_or_default()
    }
    fn close_log(&mut self, window: &mut Window, cx: &mut Context<Self>);
}
#[derive(Clone)]
struct LogScrollThumbDrag;

pub fn render<H: LogHost>(
    host: &H,
    p: Palette,
    width: f32,
    fixed_width: bool,
    cx: &mut Context<H>,
) -> AnyElement {
    let user_tab = host.ui().user;
    let (first, user_lines) = host.store(cx).rows(true);
    let end = first + user_lines.len();
    if user_tab {
        host.ui().seen.set(end);
    }
    let unread = !user_lines.is_empty() && host.ui().seen.get() < end;
    let tab = |label: &'static str, w: f32, active: bool, id: &'static str, badge: bool| {
        div()
            .id(id)
            .debug_selector(move || id.into())
            .w(sp(w))
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .gap(sp(4.))
            .cursor_pointer()
            .text_size(sp(10.))
            .font_weight(if active {
                FontWeight::BOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(if active { p.text_title } else { p.text_muted })
            .when(active, |d| d.border_b_2().border_color(p.accent_blue))
            .child(label)
            .when(badge, |d| {
                d.child(div().size(sp(5.)).rounded(sp(3.)).bg(p.accent_amber))
            })
    };
    let glass = |id: &'static str, name: &'static str, on: bool| {
        div()
            .id(id)
            .debug_selector(move || id.into())
            .size(sp(22.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(sp(3.))
            .bg(p.glass_bg)
            .border_1()
            .border_color(if on { p.accent_blue } else { p.glass_border })
            .cursor_pointer()
            .hover(|d| d.border_color(p.accent_blue))
            .child(icon(
                name,
                12.,
                if on { p.accent_blue } else { p.text_secondary },
            ))
    };
    // Wrap width in unscaled units (log_w minus scrollbar and padding);
    // the mono advance estimate errs a touch narrow so lines never clip.
    let cols = (((width - 10.0 - 16.0).max(40.0) / (11.0 * 0.62)) as usize)
        .saturating_sub(1)
        .max(8);
    {
        let mut w = host.ui().wrap.borrow_mut();
        let (first, src) = host.store(cx).rows(user_tab);
        w.update(user_tab, cols, first, src);
        if host.ui().follow && !w.segs.is_empty() {
            host.ui()
                .scroll
                .scroll_to_item(w.segs.len() - 1, ScrollStrategy::Top);
        }
    }
    let seg_count = host.ui().wrap.borrow().segs.len();

    let list = uniform_list(
        "log-lines",
        seg_count,
        cx.processor(move |this, range: std::ops::Range<usize>, _window, _cx| {
            let w = this.ui().wrap.borrow();
            let (first, src) = this.store(_cx).rows(this.ui().user);
            range
                .map(|i| {
                    let Some(&(li, b0, b1)) = w.segs.get(i) else {
                        return div();
                    };
                    let Some(line) = li.checked_sub(first).and_then(|i| src.get(i)) else {
                        return div();
                    };
                    let color = match line.level {
                        applog::Level::Warning => p.accent_amber,
                        applog::Level::Error => p.accent_red,
                        applog::Level::State => p.accent_blue,
                        _ => p.text_primary,
                    };
                    let first = b0 == 0;
                    div()
                        .h(sp(18.))
                        .pl(sp(if first { 8. } else { 22. }))
                        .pr(sp(8.))
                        .flex()
                        .items_center()
                        // thin divider between entries (not between wrapped rows)
                        .when(first && i > 0, |d| {
                            d.border_t_1().border_color(alpha(p.pane_border, 0.55))
                        })
                        .text_size(sp(11.))
                        .font_family(MONO_FONT)
                        .text_color(color)
                        .whitespace_nowrap()
                        .child(SharedString::from(
                            line.text[b0 as usize..b1 as usize].to_string(),
                        ))
                })
                .collect()
        }),
    )
    .track_scroll(&host.ui().scroll)
    .size_full()
    .py(sp(4.));

    // Scrollbar: thumb from the list's scroll offset (same pattern as the
    // event table); drag the thumb to scroll.
    let handle = host.ui().scroll.clone();
    let (offset_y, content_h, view_h) = {
        let st = handle.0.borrow();
        let (view_h, content_h) = st
            .last_item_size
            .map(|s| (f32::from(s.item.height), f32::from(s.contents.height)))
            .unwrap_or((1.0, 0.0));
        (-f32::from(st.base_handle.offset().y), content_h, view_h)
    };
    let frac_view = if content_h > 0.0 {
        (view_h / content_h).clamp(0.02, 1.0)
    } else {
        1.0
    };
    let frac_pos = if content_h > view_h {
        (offset_y / (content_h - view_h)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let handle2 = handle.clone();
    let grab: std::rc::Rc<std::cell::Cell<f32>> = std::rc::Rc::new(std::cell::Cell::new(0.0));
    let grab2 = grab.clone();
    let scrollbar = div()
        .id("log-scrollbar")
        .w(sp(10.))
        .h_full()
        .flex_shrink_0()
        .bg(p.pane_header_bg)
        .border_l_1()
        .border_color(p.pane_border)
        .relative()
        .child(
            div()
                .id("log-scroll-thumb")
                .absolute()
                .left(sp(2.))
                .right(sp(2.))
                .top(relative(frac_pos * (1.0 - frac_view)))
                .h(relative(frac_view))
                .rounded(sp(3.))
                .bg(alpha(p.text_muted, 0.55))
                .hover(|d| d.bg(alpha(p.text_muted, 0.85)))
                .cursor_pointer()
                .on_drag(LogScrollThumbDrag, move |_, offset, _, cx| {
                    grab.set(f32::from(offset.y));
                    cx.new(|_| EmptyView)
                }),
        )
        .on_drag_move(
            cx.listener(move |this, e: &DragMoveEvent<LogScrollThumbDrag>, _, cx| {
                let track_h = f32::from(e.bounds.size.height).max(1.0);
                let y = f32::from(e.event.position.y) - f32::from(e.bounds.origin.y);
                let (vh, content) = {
                    let st = handle2.0.borrow();
                    st.last_item_size
                        .map(|s| {
                            (
                                f32::from(s.item.height).max(1.0),
                                f32::from(s.contents.height),
                            )
                        })
                        .unwrap_or((1.0, 0.0))
                };
                let thumb_h = track_h * (vh / content.max(1.0)).clamp(0.02, 1.0);
                let frac = ((y - grab2.get()) / (track_h - thumb_h).max(1.0)).clamp(0.0, 1.0);
                let new_off = (content - vh).max(0.0) * frac;
                let cur = handle2.0.borrow().base_handle.offset();
                handle2
                    .0
                    .borrow()
                    .base_handle
                    .set_offset(point(cur.x, px(-new_off)));
                // dragging the thumb off the tail pauses auto-scroll
                this.ui_mut().follow = frac >= 1.0;
                cx.notify();
            }),
        );

    div()
        .id("log-sidebar")
        .debug_selector(|| "log-sidebar".into())
        .when(fixed_width, |el| el.w(sp(width)))
        .when(!fixed_width, |el| el.w_full())
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        // The main toolbar can extend beneath this pane at narrow widths.
        // Its obscured hitboxes must not receive the log's mouse events.
        .occlude()
        .bg(p.sidebar_bg)
        .border_l_1()
        .border_color(p.sidebar_border)
        .child(
            div()
                .relative()
                .min_h(sp(28.))
                .flex_shrink_0()
                .flex()
                .flex_wrap()
                .items_center()
                .px(sp(4.))
                // Reserve the close button's corner even when actions wrap.
                .pr(sp(30.))
                .gap(sp(4.))
                .bg(p.pane_header_bg)
                .border_b_1()
                .border_color(alpha(p.pane_border, 0.5))
                .child(
                    div()
                        .h(sp(28.))
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .child(
                            tab("System", 52., !user_tab, "log-tab-system", false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.ui_mut().user = false;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            tab("User", 42., user_tab, "log-tab-user", unread && !user_tab)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ui_mut().user = true;
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .h(sp(28.))
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(sp(4.))
                        .child(glass("log-clear", "trash", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                let user = this.ui().user;
                                this.change_store(cx, |store| store.clear(user));
                                cx.notify();
                            },
                        )))
                        .child(glass("log-copy", "copy", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    this.store(cx).all_text(this.ui().user),
                                ));
                                this.feedback(LogFeedback::Copied, cx);
                            },
                        )))
                        .child(glass("log-save", "save", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                let text = this.store(cx).all_text(this.ui().user);
                                let dir = this.save_dir(cx);
                                let rx = cx.prompt_for_new_path(&dir, Some("viewalyzer-log.txt"));
                                cx.spawn(async move |this, cx| {
                                    if let Ok(Ok(Some(p))) = rx.await {
                                        let path = p.clone();
                                        let res = cx
                                            .background_executor()
                                            .spawn(async move { std::fs::write(path, text) })
                                            .await;
                                        let _ = this.update(cx, |this, cx| {
                                            this.feedback(
                                                match res {
                                                    Ok(()) => LogFeedback::Saved(p),
                                                    Err(err) => {
                                                        LogFeedback::SaveFailed(err.to_string())
                                                    }
                                                },
                                                cx,
                                            )
                                        });
                                    }
                                })
                                .detach();
                            },
                        )))
                        .child(
                            glass("log-autoscroll", "arrow-down-to-line", host.ui().follow)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ui_mut().follow = !this.ui().follow;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    glass("log-close", "x", false)
                        .absolute()
                        .top(sp(3.))
                        .right(sp(4.))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_log(window, cx);
                            cx.stop_propagation();
                            cx.notify();
                        })),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .child(div().flex_1().min_w_0().child(list))
                .child(scrollbar),
        )
        .into_any_element()
}

/// Wrapped-log index: one entry per rendered row, pointing into a log line.
/// Rebuilt when the tab, the wrap width, or the line count changes, so
/// uniform_list keeps virtualizing 50k lines at fixed row height.
#[derive(Default)]
struct LogWrap {
    tab_user: bool,
    cols: usize,
    end: usize,
    /// (line index, byte start, byte end)
    segs: VecDeque<(usize, u32, u32)>,
}

/// Greedy word wrap for one line: byte ranges of at most `cols` chars,
/// breaking at spaces where possible and hard-chopping longer tokens.
fn wrap_line(text: &str, cols: usize, out: &mut VecDeque<(usize, u32, u32)>, line_idx: usize) {
    let mut start = 0usize; // byte offset of the current segment
    let mut count = 0usize; // chars in the current segment
    let mut last_space = None; // byte offset just after the last space
    for (bi, ch) in text.char_indices() {
        if count >= cols {
            let cut = last_space.filter(|&sp_| sp_ > start).unwrap_or(bi);
            out.push_back((line_idx, start as u32, cut as u32));
            start = cut;
            count = text[start..bi].chars().count();
            last_space = None;
        }
        if ch == ' ' {
            last_space = Some(bi + 1);
        }
        count += 1;
    }
    if start < text.len() || text.is_empty() {
        out.push_back((line_idx, start as u32, text.len() as u32));
    }
}

impl LogWrap {
    fn update(&mut self, user: bool, cols: usize, first: usize, lines: &VecDeque<applog::Line>) {
        if self.tab_user != user || self.cols != cols {
            self.segs.clear();
            self.end = first;
            self.tab_user = user;
            self.cols = cols;
        }
        while self.segs.front().is_some_and(|(line, _, _)| *line < first) {
            self.segs.pop_front();
        }
        for index in self.end.saturating_sub(first)..lines.len() {
            wrap_line(&lines[index].text, cols, &mut self.segs, first + index);
        }
        self.end = first + lines.len();
    }
}

#[cfg(test)]
mod tests {
    use super::{applog, LogWrap};

    #[test]
    fn wrapped_rows_survive_eviction_and_clear_between_frames() {
        let mut store = applog::LogStore::default();
        let mut index = LogWrap::default();
        let line = |s: &str| applog::Line {
            level: applog::Level::Data,
            text: s.into(),
        };
        store.append(false, line("abcdef"));
        for _ in 1..applog::MAX_LINES {
            store.append(false, line("q"));
        }
        let (first, rows) = store.rows(false);
        index.update(false, 3, first, rows);
        store.append(false, line("βγ"));
        let (first, rows) = store.rows(false);
        index.update(false, 3, first, rows);
        assert_eq!(index.segs.front().unwrap().0, first);
        assert_eq!(index.segs.len(), rows.len());
        assert_eq!(index.segs.back().unwrap().2 as usize, "βγ".len());
        store.clear(false);
        store.append(false, line("new"));
        let (first, rows) = store.rows(false);
        index.update(false, 3, first, rows);
        assert_eq!(index.segs, [(first, 0, 3)]);
    }
}
