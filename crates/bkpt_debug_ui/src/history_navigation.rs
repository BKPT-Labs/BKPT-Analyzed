// SPDX-License-Identifier: GPL-3.0-or-later
//! Historical Code is a separate read-only viewport; live frames stay untouched.
use crate::native_source::SourceView as InputState;
use crate::{CodeMode, CorePresentation, DebugWorkspace, PanelKind, workspace::button};
use bkpt_debug_model::config::CoreRole;
use bkpt_debug_runtime::{HistoryCommand as H, HistoryPrecision, HistoryRecording, history_query as q};
use gpui::{prelude::*, *};
use gpui_component::{
    IconName, Sizable,
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use va_gpui_kit::theme::{Palette, MONO_FONT, current_palette, sp};

#[derive(Default)]
pub(crate) struct HistoryNavigation {
    active: bool,
    ticket: u64,
    applied_ticket: u64,
    reveal_source: bool,
    focus_from_cursor: bool,
    generation: u64,
    path: Option<PathBuf>,
    line: u32,
    pc: Option<u32>,
    label: String,
    message: Option<String>,
    pending: Option<PathBuf>,
    ready: Option<(PathBuf, String)>,
    inputs: BTreeMap<PathBuf, Entity<InputState>>,
    applied: Option<(PathBuf, u32)>,
    provenance: Option<(PathBuf, serde_json::Value)>,
    role: Option<CoreRole>,
    disassembly_pc: Option<u32>,
    disassembly_task: Option<Task<()>>,
    #[cfg(feature = "automation")]
    pub(crate) painted_code: std::rc::Rc<std::cell::RefCell<BTreeMap<u64, serde_json::Value>>>,
}
impl DebugWorkspace {
    pub(crate) fn history_code_active(&self) -> bool {
        self.live.trace_ui.history.navigation.active
    }
    pub(crate) fn history_code_for(&self, role: Option<&CoreRole>) -> bool {
        let nav = &self.live.trace_ui.history.navigation;
        nav.active && nav.role.as_ref() == role
    }
    fn history_instructions(&self) -> Option<&q::Response> {
        let pc = self.live.trace_ui.history.navigation.pc? & !1;
        self.live.snapshot.history.selected.as_ref()?.disassembly.as_ref()
            .filter(|r| r.rows.iter().any(|row| matches!(row, q::Row::Instruction(i) if i.address == pc)))
    }
    fn sync_history_code_disassembly(&mut self, cx: &mut Context<Self>) {
        let nav = &mut self.live.trace_ui.history.navigation;
        if !nav.active || self.code_mode == CodeMode::Source || nav.pc.is_none() {
            nav.disassembly_task = None;
            nav.disassembly_pc = None;
            return;
        }
        let pc = nav.pc.unwrap();
        if nav.disassembly_pc == Some(pc) { return; }
        nav.disassembly_pc = Some(pc);
        nav.disassembly_task = None;
        if self.history_instructions().is_some() { return; }
        let Some(recording) = self.live.snapshot.history.selected.clone() else { return };
        let provenance = (recording.path.clone(), serde_json::to_value(&recording.summary.source).unwrap_or_default());
        if self.live.trace_ui.history.navigation.provenance.as_ref() != Some(&provenance) { return; }
        // Keep only the newest scrub position and wait for the existing history
        // reader. Disassembly is offline and must never query the live target.
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
            loop {
                let waiting = this.update(cx, |this, cx| {
                    let nav = &this.live.trace_ui.history.navigation;
                    if !nav.active || nav.pc != Some(pc) || nav.provenance.as_ref() != Some(&provenance)
                        || this.code_mode == CodeMode::Source {
                        return false;
                    }
                    if this.live.snapshot.history.pending.is_some() { return true; }
                    if this.history_instructions().is_none() {
                        let toolchain_prefix = this.history_disassembly_prefix(cx);
                        this.history_action(H::Disassembly {
                            pc, toolchain_prefix,
                        }.for_recording(recording.clone()), cx);
                    }
                    false
                }).unwrap_or(false);
                if !waiting { break; }
                cx.background_executor().timer(std::time::Duration::from_millis(50)).await;
            }
        });
        self.live.trace_ui.history.navigation.disassembly_task = Some(task);
    }
    pub(crate) fn history_code_disassembly(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let nav = &self.live.trace_ui.history.navigation;
        let mut body = div().flex().flex_col().flex_1().min_w_0().min_h_0()
            .bg(p.editor_bg).text_size(sp(11.))
            .child(div().px(sp(8.)).py(sp(3.)).text_color(p.text_dim).child("Instructions · frozen ELF"));
        if let Some(response) = self.history_instructions() {
            let mut rows = div().id(("code-history-instructions", u64::from(nav.pc.unwrap_or(0))))
                .flex_1().min_h_0().overflow_y_scroll();
            // Start at the scrubbed PC even when reusing a wider response.
            for row in &response.rows {
                if let q::Row::Instruction(i) = row {
                    let selected = Some(i.address) == nav.pc.map(|pc| pc & !1);
                    if i.address < (nav.pc.unwrap_or(0) & !1) { continue; }
                    rows = rows.child(div().px(sp(8.)).font_family(MONO_FONT).text_ellipsis()
                        .when(selected, |d| d.bg(p.info_soft))
                        .child(format!("{:08x}  {}", i.address, i.instruction)));
                }
            }
            body = body.child(rows);
        } else {
            let state = &self.live.snapshot.history;
            let message = if nav.pc.is_none() {
                "No recorded instruction at this position".to_owned()
            } else if state.pending.is_some() {
                "Loading frozen instructions…".to_owned()
            } else {
                state.error.clone().or_else(|| state.selected.as_ref()?.disassembly.as_ref()?.reason.clone())
                    .unwrap_or_else(|| "Loading frozen instructions…".into())
            };
            body = body.child(div().p(sp(8.)).text_color(p.text_dim).child(message));
            if nav.pc.is_some() {
                body = body.child(button("history-code-retry", "Reload instructions", p)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.live.trace_ui.history.navigation.disassembly_pc = None;
                        cx.notify();
                    })));
            }
        }
        body.into_any_element()
    }
    pub(crate) fn history_view_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = self.history_view_preferences;
        let owner = cx.weak_entity();
        Button::new("history-view-settings")
            .ghost()
            .xsmall()
            .icon(IconName::Settings)
            .tooltip("History view settings")
            .dropdown_menu(move |mut menu, _, _| {
                for (key, label, checked) in [
                    ("follow_source", "Follow source on hover", p.follow_source),
                    ("depth_heat", "Depth heat gradient", p.depth_heat),
                    ("gray_grouped", "Gray grouped calls", p.gray_grouped),
                    ("tooltips", "Show call details on hover", p.tooltips),
                    ("inspector", "Show call inspector", p.inspector),
                    ("fold_recursion", "Fold recursive calls", p.fold_recursion),
                ] {
                    let owner = owner.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(
                        move |_, _, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                this.set_history_view_preference(key, !checked, cx)
                            });
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }
    pub(crate) fn set_history_view_preference(
        &mut self,
        key: &str,
        value: bool,
        cx: &mut Context<Self>,
    ) {
        let p = &mut self.history_view_preferences;
        match key {
            "follow_source" => p.follow_source = value,
            "depth_heat" => p.depth_heat = value,
            "gray_grouped" => p.gray_grouped = value,
            "tooltips" => p.tooltips = value,
            "inspector" => p.inspector = value,
            "fold_recursion" => p.fold_recursion = value,
            _ => return,
        }
        self.save_layout();
        cx.notify();
    }
    pub(crate) fn follow_history_position(&mut self, recording: Arc<HistoryRecording>, position: u64, cx: &mut Context<Self>) {
        self.request_history_position(recording, position, true, true, cx);
    }
    pub(crate) fn follow_history_frame(&mut self, recording: Arc<HistoryRecording>, position: u64, reveal_source: bool, cx: &mut Context<Self>) {
        self.request_history_position(recording, position, reveal_source, false, cx);
    }
    fn request_history_position(&mut self, recording: Arc<HistoryRecording>, position: u64, reveal_source: bool, focus_from_cursor: bool, cx: &mut Context<Self>) {
        let nav = &mut self.live.trace_ui.history.navigation;
        nav.ticket = nav.ticket.wrapping_add(1);
        nav.reveal_source = reveal_source;
        nav.focus_from_cursor = focus_from_cursor;
        let ticket = nav.ticket;
        self.history_action(H::Cursor { position, ticket }.for_recording(recording), cx);
    }
    pub(crate) fn return_to_live_code(&mut self, cx: &mut Context<Self>) {
        self.live.trace_ui.history.analysis.selection = None;
        let nav = &mut self.live.trace_ui.history.navigation;
        nav.active = false;
        nav.ticket = nav.ticket.wrapping_add(1);
        nav.generation += 1;
        nav.pending = None;
        nav.ready = None;
        nav.applied = None;
        nav.disassembly_pc = None;
        nav.disassembly_task = None;
        let history = &self.live.trace_ui.history;
        for graph in history.graph.iter().chain(history.beside.values()).cloned() {
            cx.defer(move |cx| graph.update(cx, |graph, cx| graph.cancel_follow(cx)));
        }
        cx.notify();
    }
    pub(crate) fn clear_history_selection(&mut self, cx: &mut Context<Self>) {
        self.live.trace_ui.history.selection_cleared = true;
        self.return_to_live_code(cx);
    }
    pub(crate) fn apply_history_cursor(&mut self, cx: &mut Context<Self>) {
        self.sync_history_front(cx);
        self.apply_history_function_selection(cx);
        let Some(cursor) = self.live.snapshot.history.cursor.clone() else {
            return;
        };
        let role = self.live.snapshot.connection.as_ref()
            .and_then(|c| c.cores().iter().find(|(_, core)| core.endpoint == cursor.source.core_id))
            .map(|(role, _)| role.clone())
            .or_else(|| self.live.snapshot.history.front.clone())
            .or_else(|| self.presentations.views.get(&PanelKind::Source).and_then(|v| v.selected.clone()));
        let nav = &mut self.live.trace_ui.history.navigation;
        if cursor.ticket != nav.ticket || cursor.ticket == nav.applied_ticket {
            return;
        }
        if !self
            .live
            .snapshot
            .history
            .selected
            .as_ref()
            .is_some_and(|r| {
                r.path == cursor.recording
                    && serde_json::to_value(&r.summary.source).ok()
                        == serde_json::to_value(&cursor.source).ok()
            })
        {
            return;
        }
        nav.applied_ticket = cursor.ticket;
        let focused_function = nav.focus_from_cursor.then_some(cursor.function_id).flatten();
        let provenance = (
            cursor.recording.clone(),
            serde_json::to_value(&cursor.source).unwrap_or_default(),
        );
        if nav.provenance.as_ref() != Some(&provenance) {
            nav.inputs.clear();
            nav.applied = None;
            nav.generation += 1;
            nav.pending = None;
            nav.ready = None;
            nav.provenance = Some(provenance);
            nav.role = role;
            nav.disassembly_pc = None;
            nav.disassembly_task = None;
        }
        nav.pc = cursor.pc;
        if let Some(view) = self.presentations.views.get_mut(&PanelKind::Source) {
            if view.mode == CorePresentation::Selected
                && nav.role.as_ref().is_some_and(|role| view.slots.iter().any(|(r, _)| r == role))
            {
                view.selected = nav.role.clone();
            }
        }
        nav.label = format!(
            "{} · {} · {}",
            cursor.function,
            cursor.position,
            match cursor.precision {
                HistoryPrecision::RecordedBranch => "recorded branch",
                HistoryPrecision::FunctionEntry => "function entry",
                HistoryPrecision::Gap => "trace gap",
                HistoryPrecision::Unavailable => "no source position",
            }
        );
        if let Some(function) = focused_function {
            if let Some(recording) = self.live.snapshot.history.selected.clone() {
                self.focus_history_function(&recording, function, cx);
            }
        }
        let nav = &mut self.live.trace_ui.history.navigation;
        if let Some(line) = cursor
            .line
            .filter(|l| *l > 0)
            .filter(|_| !cursor.file.is_empty())
        {
            self.history_source(cursor.file, line as i64, cx);
        } else {
            nav.active = true;
            nav.path = None;
            nav.applied = None;
            nav.generation += 1;
            nav.pending = None;
            nav.ready = None;
            nav.message = Some(
                cursor
                    .reason
                    .unwrap_or_else(|| "No recorded source location at this position".into()),
            );
            self.reveal_history_source(cx);
        }
    }
    fn reveal_history_source(&mut self, cx: &mut Context<Self>) {
        if self.live.trace_ui.history.navigation.reveal_source {
            self.reveal_panel(PanelKind::Source, cx);
        } else {
            self.notify_existing_panel_bodies(&[PanelKind::Source], cx);
        }
    }
    pub(crate) fn history_source(&mut self, file: String, line: i64, cx: &mut Context<Self>) {
        let path = self.source_path(&file);
        let nav = &mut self.live.trace_ui.history.navigation;
        if nav.path.as_ref() != Some(&path) {
            nav.generation += 1;
            nav.pending = None;
            nav.ready = None;
            nav.applied = None;
        }
        nav.active = true;
        nav.path = Some(path.clone());
        nav.line = line.max(1).min(u32::MAX as i64) as u32;
        nav.message = None;
        if nav.inputs.contains_key(&path)
            || nav.pending.as_ref() == Some(&path)
            || nav.ready.as_ref().is_some_and(|(p, _)| p == &path)
        {
            self.reveal_history_source(cx);
            return;
        }
        nav.generation += 1;
        let generation = nav.generation;
        nav.pending = Some(path.clone());
        nav.ready = None;
        nav.message = Some("Loading current source…".into());
        cx.spawn(async move |this, cx| {
            let read = path.clone();
            let result = cx
                .background_spawn(async move {
                    let size = std::fs::metadata(&read)
                        .map_err(|e| format!("{}: {e}", read.display()))?
                        .len();
                    if size > 4 * 1024 * 1024 {
                        return Err("Source file exceeds the 4 MiB preview limit".to_owned());
                    }
                    std::fs::read_to_string(&read).map_err(|e| format!("{}: {e}", read.display()))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let nav = &mut this.live.trace_ui.history.navigation;
                if !nav.active || nav.generation != generation || nav.path.as_ref() != Some(&path) {
                    return;
                }
                nav.pending = None;
                match result {
                    Ok(text) => {
                        nav.ready = Some((path, text));
                        nav.message = None;
                    }
                    Err(e) => nav.message = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
        self.reveal_history_source(cx);
    }
    pub(crate) fn history_code_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let nav = &self.live.trace_ui.history.navigation;
        if nav.active
            && !self
                .live
                .snapshot
                .history
                .selected
                .as_ref()
                .is_some_and(|r| {
                    nav.provenance.as_ref()
                        == Some(&(
                            r.path.clone(),
                            serde_json::to_value(&r.summary.source).unwrap_or_default(),
                        ))
                })
        {
            self.return_to_live_code(cx);
        }
        self.sync_history_code_disassembly(cx);
        let p = current_palette(cx);
        let nav = &mut self.live.trace_ui.history.navigation;
        if !nav.active {
            return;
        }
        if let Some((path, text)) = nav.ready.take() {
            let input = crate::native_source::preview(text, &path, window, cx);
            if nav.inputs.len() >= 8 {
                nav.inputs.clear();
            }
            nav.inputs.insert(path, input);
        }
        let Some(path) = nav.path.as_ref() else {
            return;
        };
        let location = (path.clone(), nav.line);
        if nav.applied.as_ref() == Some(&location) {
            return;
        }
        if let Some(input) = nav.inputs.get(path) {
            input.update(cx, |input, cx| {
                input.reveal_line_centered(nav.line.saturating_sub(1), cx);
                input.set_line_backgrounds(
                    vec![(nav.line.saturating_sub(1), p.info_soft.into())],
                    cx,
                );
            });
            nav.applied = Some(location);
        }
    }
    pub(crate) fn history_code_header(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let nav = &self.live.trace_ui.history.navigation;
        if !nav.active {
            return None;
        }
        Some(
            div()
                .flex()
                .h(sp(26.))
                .px(sp(8.))
                .flex_shrink_0()
                .items_center()
                .min_w_0()
                .overflow_hidden()
                .gap(sp(6.))
                .text_size(sp(11.))
                .bg(p.surface)
                .child(div().flex_shrink_0().text_color(p.info).child("Trace"))
                .child(
                    div().flex_1().min_w_0().text_ellipsis().child(
                        nav.path
                            .as_ref()
                            .map(|p| format!("{}:{}", p.display(), nav.line))
                            .unwrap_or_else(|| nav.label.clone()),
                    ),
                )
                .child(
                    button("history-return-live", "Return to live", p)
                        .flex_shrink_0()
                        .on_click(cx.listener(|this, _, _, cx| this.return_to_live_code(cx))),
                )
                .into_any_element(),
        )
    }
    pub(crate) fn history_code_body(
        &self,
        p: &Palette,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let nav = &self.live.trace_ui.history.navigation;
        if !nav.active {
            return None;
        }
        let mut body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .size_full()
            .bg(p.editor_bg)
            .child(
                div()
                    .px(sp(8.))
                    .py(sp(3.))
                    .text_size(sp(11.))
                    .text_ellipsis()
                    .text_color(p.text_dim)
                    .child(format!(
                        "{} · Current source text; recording and ELF are frozen",
                        nav.label
                    )),
            );
        if let Some(message) = &nav.message {
            body = body.child(div().p(sp(8.)).text_color(p.warn).child(message.clone()));
        } else if let Some(input) = nav.path.as_ref().and_then(|p| nav.inputs.get(p)) {
            body = body.child(crate::native_source::editor(input));
        }
        Some(body.into_any_element())
    }
    #[cfg(feature = "automation")]
    pub(crate) fn history_code_snapshot(&self, cx: &App) -> serde_json::Value {
        let n = &self.live.trace_ui.history.navigation;
        let input = n.path.as_ref().and_then(|p| n.inputs.get(p));
        serde_json::json!({"active":n.active,"ticket":n.ticket,"appliedTicket":n.applied_ticket,"path":n.path,"line":n.line,
            "role":n.role,"pc":n.pc,"instructionRows":self.history_instructions().map_or(0,|r|r.rows.len()),"paintedCode":*n.painted_code.borrow(),
            "label":n.label,"message":n.message,"cachedFiles":n.inputs.len(),"bufferRevision":input.map(|i| i.read(cx).buffer_revision(cx))})
    }
}
