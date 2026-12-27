// SPDX-License-Identifier: GPL-3.0-or-later
//! A bounded viewer of retained instruction histories, for ETM and N-Trace.
use crate::{workspace::button, DebugWorkspace, PanelKind};
use bkpt_debug_runtime::history_query as q;
use bkpt_debug_runtime::{Command, HistoryCommand as H};
use gpui::{prelude::*, *};
use gpui_component::tooltip::Tooltip;

use va_gpui_kit::theme::{sp, Palette, MONO_FONT};

#[derive(Default)]
pub(crate) struct HistoryUi {
    pub(crate) setup: crate::history_setup::HistorySetupUi,
    confirm_clear: Option<Option<std::path::PathBuf>>,
    pub(crate) graph: Option<Entity<crate::history_graph::HistoryGraph>>,
    pub(crate) analysis: crate::history_analysis::AnalysisUi,
    pub(crate) navigation: crate::history_navigation::HistoryNavigation,
    pub(crate) selection_cleared: bool,
    #[cfg(feature="automation")]
    pub(crate) sweep_frames: u64,
}
pub(crate) fn bytes(n: u64) -> String {
    if n >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", n as f64 / (1024. * 1024. * 1024.))
    } else if n >= 1024 * 1024 {
        format!("{:.1} MiB", n as f64 / (1024. * 1024.))
    } else {
        format!("{:.1} KiB", n as f64 / 1024.)
    }
}
impl DebugWorkspace {
    pub(crate) fn history_disassembly_prefix(&self, _cx: &App) -> Option<String> {
        None // The runtime resolves the configured Toolkit toolchain off the UI thread.
    }
    #[cfg(feature = "automation")]
    pub(crate) fn history_call_blocks(&self, cx: &App) -> usize {
        self.live.trace_ui.history.graph.as_ref().map_or(0, |g| g.read(cx).blocks())
    }
    /// Open a decoded history file or recording directory in the shared viewer.
    pub fn open_history_recording(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        self.reveal_panel(PanelKind::EtmHistory, cx);
        self.history_action(H::Open(path), cx);
    }
    fn choose_history_recording(&mut self, cx: &mut Context<Self>) {
        let generation = self.live.generation;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open history.vadb recording".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        if generation == this.live.generation {
                            this.open_history_recording(path, cx);
                        }
                    });
                }
            }
        }).detach();
    }
    pub(crate) fn history_action(&mut self, mut action: H, cx: &mut Context<Self>) {
        let selected_action = match &action { H::Inspect { action, .. } => action.as_ref(), _ => &action };
        if matches!(selected_action, H::SelectInvocation(_)) {
            self.live.trace_ui.history.analysis.selection = None;
        }
        if matches!(selected_action,H::SelectInvocation(_) | H::SelectFunction { .. } | H::Open(_) | H::Follow | H::FollowCore(_)) {
            self.live.trace_ui.history.selection_cleared=false;
        }
        if matches!(action, H::Open(_) | H::Follow | H::FollowCore(_)) {
            self.return_to_live_code(cx);
            self.live.trace_ui.history.graph = None;
        }
        if action.is_inspection() {
            let Some(recording) = self.live.snapshot.history.selected.clone() else { return };
            action = action.for_recording(recording);
        }
        self.command(Command::History(action), cx);
    }
    pub(crate) fn history_recordings(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.live.snapshot.history;
        let root = self
            .live
            .setup
            .as_ref()
            .map(|s| s.root.join(".bkpt/trace-history"))
            .unwrap_or_default();
        let mut body = div()
            .flex()
            .flex_col()
            .gap(sp(4.))
            .border_t_1()
            .border_color(p.border)
            .pt(sp(6.));
        let root_label = root.display().to_string();
        let copy_root = root_label.clone();
        body = body.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(sp(8.))
                .child(
                    div()
                        .flex_1()
                        .child(format!("Recordings · {}", bytes(state.store.bytes))),
                )
                .child(button("history-refresh", "Refresh", p).on_click(
                    cx.listener(|this, _, _, cx| this.history_action(H::RefreshRecordings, cx)),
                ))
                .child(button("history-open-file", "Open recording…", p).on_click(
                    cx.listener(|this, _, _, cx| this.choose_history_recording(cx)),
                ))
                .child(button("history-functions", "Functions", p).on_click(cx.listener(|this, _, _, cx| this.reveal_panel(PanelKind::EtmFunctions, cx))))
                .child(button("history-call-graph", "Call graph", p).on_click(cx.listener(|this, _, _, cx| this.reveal_panel(PanelKind::EtmCallGraph, cx))))
                .child(
                    button("history-copy-root", "Copy path", p).on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_root.clone()))
                    }),
                )
                .child(
                    button("history-clear", "Clear all", p).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.live.trace_ui.history.confirm_clear = Some(None);
                            cx.notify();
                        },
                    )),
                ),
        );
        body = body.child(
            div()
                .id("history-storage-path")
                .font_family(MONO_FONT)
                .text_color(p.text_dim)
                .text_ellipsis()
                .child(root_label.clone())
                .tooltip(move |window, cx| Tooltip::new(root_label.clone()).build(window, cx)),
        );
        if state.store.bytes > 1024 * 1024 * 1024 {
            body = body.child(
                div()
                    .text_color(p.warn)
                    .child("Stored history exceeds 1 GiB. Clear unneeded sessions below."),
            );
        }
        if state.protects_recordings() {
            body=body.child(div().text_color(p.text_faint).child("Capture, decoding or reads are active. Stored recordings are protected until they finish."));
        }
        if let Some(target) = &self.live.trace_ui.history.confirm_clear {
            let target = target.clone();
            let confirm = target.clone();
            body = body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(sp(6.))
                    .child(if target.is_some() {
                        "Delete this session's raw captures, decoded history and frozen ELF?"
                    } else {
                        "Delete all owned history sessions in this project?"
                    })
                    .child(
                        button("history-delete-confirm", "Delete", p)
                            .text_color(p.danger)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.live.trace_ui.history.confirm_clear = None;
                                this.history_action(
                                    confirm
                                        .clone()
                                        .map(H::DeleteSession)
                                        .unwrap_or(H::ClearRecordings),
                                    cx,
                                );
                            })),
                    )
                    .child(
                        button("history-delete-cancel", "Cancel", p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.live.trace_ui.history.confirm_clear = None;
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        for (index, session) in state.store.sessions.iter().enumerate() {
            let path = session.path.clone();
            let mut row = div()
                .flex()
                .items_center()
                .gap(sp(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_ellipsis()
                        .child(session.name.clone()),
                )
                .child(bytes(session.bytes));
            if session.removable {
                row = row.child(
                    button(
                        SharedString::from(format!("history-delete-{index}")),
                        "Delete session",
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.live.trace_ui.history.confirm_clear = Some(Some(path.clone()));
                        cx.notify();
                    })),
                );
            }
            body = body.child(row);
            for (n, recording) in state
                .store
                .recordings
                .iter()
                .enumerate()
                .filter(|(_, r)| r.path.starts_with(&session.path))
            {
                let path = recording.path.clone();
                body = body.child(
                    button(
                        SharedString::from(format!("history-recording-{n}")),
                        SharedString::from(format!(
                            "{} · {:?}",
                            recording
                                .path
                                .strip_prefix(&session.path)
                                .unwrap_or(&recording.path)
                                .display(),
                            recording.status
                        )),
                        p,
                    )
                    .ml(sp(12.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_history_recording(path.clone(), cx);
                    })),
                );
            }
        }
        if state.store.truncated {
            body = body.child(
                div()
                    .text_color(p.warn)
                    .child("Recording scan reached its limit; this list and size are incomplete."),
            );
        }
        for error in &state.store.errors {
            body = body.child(div().text_color(p.warn).child(error.clone()));
        }
        body.into_any_element()
    }
    fn history_core_label(&self, role: &bkpt_debug_model::config::CoreRole) -> String {
        self.live.setup.as_ref().and_then(|setup| setup.session.core(role)).map_or_else(|| role.0.clone(), |core| core.label.clone())
    }
    /// Which core the view follows. Only a chip on which several cores have histories needs it.
    fn history_core_choice(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let history = &self.live.snapshot.history;
        let cores: Vec<_> = history.captures.iter().filter(|(_, capture)| capture.is_recording() || !capture.events.is_empty()).collect();
        if cores.len() < 2 { return div().hidden().into_any_element(); }
        let mut choice = div().flex().flex_wrap().items_center().gap(sp(6.)).child("Follow");
        for (role, capture) in cores {
            let target = role.clone();
            let newest = capture.events.iter().rev().find_map(|event| event.error.as_ref().map(|_| " · failed"));
            choice = choice.child(button(SharedString::from(format!("history-core-{}", role.0)), format!("{}{}", self.history_core_label(role), newest.unwrap_or_default()), p)
                .when(history.followed.as_ref() == Some(role), |button| button.bg(p.surface_hover).text_color(p.accent))
                .on_click(cx.listener(move |this, _, _, cx| this.history_action(H::FollowCore(target.clone()), cx))));
        }
        choice.into_any_element()
    }
    pub(crate) fn history_view(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let state = self.live.snapshot.history.clone();
        let mut body = div()
            .id("instruction-history")
            .w_full()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p(sp(8.))
            .flex()
            .flex_col()
            .gap(sp(6.))
            .bg(p.well)
            .text_size(sp(11.5));
        body = body.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(sp(6.))
                .child(div().flex_1().text_ellipsis().child(if state.selected.as_ref().is_some_and(|recording| recording.continuous()) {
                    if state.follow { "Continuous · following".to_owned() } else { "Continuous · held for inspection".to_owned() }
                } else { state.pending.clone().unwrap_or_default() }))
                .child(button("history-open-file", "Open recording…", p).on_click(
                    cx.listener(|this, _, _, cx| this.choose_history_recording(cx)),
                ))
                .child(
                    button("history-settings", "Trace settings / recordings", p).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.reveal_panel(PanelKind::HardwareTrace, cx)
                        }),
                    ),
                ),
        );
        if let Some(error) = &state.error {
            body = body.child(div().text_color(p.danger).child(error.clone()));
        }
        for (role, error) in state.captures.iter().filter_map(|(role, capture)| Some((role, capture.error.as_ref()?))) {
            let text = if state.captures.len() > 1 { format!("{}: {error}", self.history_core_label(role)) } else { error.clone() };
            body = body.child(div().text_color(p.danger).child(text));
        }
        body = body.child(self.history_core_choice(p, cx));
        let Some(recording) = &state.selected else {
            return body.child(div().text_color(p.text_dim).child("Open a saved history.vadb to view its flame graph. Keep source.json and image.elf beside it. To capture new history, enable instruction trace in Hardware Trace, run, then pause.")).into_any_element();
        };
        let source = &recording.summary.source;
        body = body.child(div().text_color(p.text_dim).text_ellipsis().child(format!(
                "History · {} · {}",
                source.core_id,
                source
                    .image_identities
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" / ")
            )));
        let Some(summary) = &recording.summary.summary else {
            return body.into_any_element();
        };
        let unit = recording
            .summary
            .meta
            .as_ref()
            .map(|m| m.unit.as_str())
            .unwrap_or("positions");
        body = body.child(div().text_color(p.text_dim).child(format!(
                "{} calls · {} functions · {unit}{}",
                summary.invocations,
                summary.functions,
                if recording
                    .summary
                    .meta
                    .as_ref()
                    .is_some_and(|m| m.snapshot_wrapped == Some(true))
                {
                    " · wrapped window"
                } else {
                    ""
                }
            )));
        if let Some(warning) = &summary.warning {
            body = body.child(div().text_color(p.warn).child(warning.clone()));
        }
        let health = recording
            .summary
            .health
            .iter()
            .filter(|h| {
                h.value != 0
                    && (h.key.contains("error")
                        || h.key.contains("warning")
                        || h.key.contains("diagnostic")
                        || h.key.contains("gap")
                        || h.key.contains("loss")
                        || h.key == "unmatched_returns")
            })
            .map(|h| format!("{} {}", h.value, h.key.replace('_', " ")))
            .collect::<Vec<_>>()
            .join(" · ");
        if !health.is_empty() {
            body = body.child(div().text_color(p.warn).child(health));
        }
        if recording.window.is_some() {
            let graph = if let Some(graph) = &self.live.trace_ui.history.graph {
                graph.update(cx, |graph, cx| graph.sync(recording.clone(), self.history_view_preferences, self.live.trace_ui.history.selection_cleared, cx));
                graph.clone()
            } else {
                let owner = cx.weak_entity();
                let preferences = self.history_view_preferences;
                let recording = recording.clone();
                let graph = cx.new(|_| crate::history_graph::HistoryGraph::new(owner, recording, preferences, self.live.trace_ui.history.selection_cleared));
                self.live.trace_ui.history.graph = Some(graph.clone());
                graph
            };
            body = body.child(graph);
        }
        body=body.child(div().text_color(p.text_faint).child("Select a call block. Red lines mark trace gaps. History positions use the recording's unit; they are not an estimated wall clock."));
        if !self.history_view_preferences.inspector || self.live.trace_ui.history.selection_cleared { return body.into_any_element(); }
        if let Some(invocation) = recording.invocation.as_ref().and_then(|r| r.value.as_ref()) {
            let function = recording.functions.get(&invocation.r#fn);
            body = body.child(div().text_color(p.text).child(format!(
                    "{} · {} – {}{}",
                    function
                        .map(|f| f.name.as_str())
                        .unwrap_or("Unknown function"),
                    invocation.t0,
                    invocation.t1,
                    if invocation.gap_reconstructed {
                        " · reconstructed across gap"
                    } else {
                        ""
                    }
                )));
            if let Some(function) = function {
                let pc = function.pc;
                let position = invocation.t0;
                let source_recording = recording.clone();
                let instructions_recording = recording.clone();
                body = body.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(sp(6.))
                        .child(format!("{}:{}", function.file, function.line))
                        .child(
                            button("history-source", "Source at entry", p).on_click(cx.listener(
                                move |this, _, _, cx| this.follow_history_position(source_recording.clone(), position, cx),
                            )),
                        )
                        .child(
                            button("history-instructions", "Frozen disassembly", p).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.history_action(
                                        H::Disassembly {
                                            pc,
                                            toolchain_prefix: None,
                                        }.for_recording(instructions_recording.clone()),
                                        cx,
                                    )
                                }),
                            ),
                        ),
                );
            }
            if let Some(stack) = &recording.stack {
                let mut frames=div().flex().flex_wrap().gap(sp(3.));
                for row in &stack.rows {
                    if let q::Row::Invocation(frame)=row {
                        let id=frame.id as u32;
                        let target = recording.clone();
                        let name=recording.functions.get(&frame.r#fn).map(|f|f.name.clone()).unwrap_or_else(||format!("#{}",frame.r#fn));
                        frames=frames.child(button(SharedString::from(format!("history-stack-{id}")),name,p)
                            .on_click(cx.listener(move|this,_,_,cx|this.history_action(H::SelectInvocation(id).for_recording(target.clone()),cx))));
                    }
                }
                body=body.child(frames);
            }
            if let Some(branches) = &recording.branches {
                body = body.child(
                    div()
                        .text_color(p.text_dim)
                        .child("Recorded branches · PC · line"),
                );
                if !branches.supported {
                    body = body.child(
                        div().text_color(p.text_faint).child(
                            branches
                                .reason
                                .clone()
                                .unwrap_or_else(|| "Branches were not recorded".into()),
                        ),
                    );
                }
                let mut rows = div()
                    .id("history-branch-list")
                    .flex_shrink_0()
                    .max_h(sp(180.))
                    .overflow_y_scroll();
                for (index, row) in branches.rows.iter().enumerate() {
                    if let q::Row::Branch(branch) = row {
                        let pc = branch.pc;
                        let position = branch.t;
                        let target = recording.clone();
                        rows = rows.child(
                            button(
                                SharedString::from(format!("history-branch-{index}")),
                                SharedString::from(format!(
                                    "{} · 0x{:08x} · {}",
                                    branch.t, pc, branch.line
                                )),
                                p,
                            )
                            .font_family(MONO_FONT)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.follow_history_position(target.clone(),position,cx);
                                },
                            )),
                        );
                    }
                }
                body = body.child(rows);
                if let Some(offset) = branches.page.as_ref().and_then(|page| page.next_offset) {
                    let id = invocation.id as u32;
                    let target = recording.clone();
                    body = body.child(
                        button("history-next-branches", "Next branches", p).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.history_action(
                                    H::Branches {
                                        invocation: id,
                                        offset,
                                    }.for_recording(target.clone()),
                                    cx,
                                )
                            },
                        )),
                    );
                }
            }
        }
        if let Some(disassembly) = &recording.disassembly {
            body = body.child(
                div()
                    .text_color(p.text_dim)
                    .child("Instructions from the frozen ELF"),
            );
            let mut instructions = div()
                .id("history-disassembly-list")
                .flex_shrink_0()
                .max_h(sp(240.))
                .overflow_y_scroll();
            if !disassembly.supported {
                body =
                    body.child(div().text_color(p.warn).child(
                        disassembly.reason.clone().unwrap_or_else(|| {
                            "Disassembly is unavailable for this recording".into()
                        }),
                    ));
            }
            for row in &disassembly.rows {
                if let q::Row::Instruction(i) = row {
                    instructions = instructions.child(
                        div()
                            .font_family(MONO_FONT)
                            .text_ellipsis()
                            .child(format!("{:08x}  {}", i.address, i.instruction)),
                    );
                }
            }
            body = body.child(instructions);
        }
        body.into_any_element()
    }
}
