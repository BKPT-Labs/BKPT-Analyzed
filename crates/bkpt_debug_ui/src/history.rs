// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared ETM / N-Trace controls and a bounded retained-history viewer.
use crate::{workspace::{button, checkbox}, DebugWorkspace, PanelKind};
use bkpt_debug_runtime::{history_protocol::Sink, history_query as q};
use bkpt_debug_runtime::{Command, HistoryCommand as H, HistorySettings};
use gpui::{prelude::*, *};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
    Sizable,
};

use va_gpui_kit::theme::{sp, Palette, MONO_FONT};

#[derive(Default)]
pub(crate) struct HistoryUi {
    inputs: Option<[Entity<InputState>; 5]>,
    subscriptions: Vec<Subscription>,
    restored: Option<(String, u64)>,
    confirm_clear: Option<Option<std::path::PathBuf>>,
    pub(crate) graph: Option<Entity<crate::history_graph::HistoryGraph>>,
    pub(crate) analysis: crate::history_analysis::AnalysisUi,
    pub(crate) navigation: crate::history_navigation::HistoryNavigation,
    pub(crate) selection_cleared: bool,
    #[cfg(feature="automation")]
    pub(crate) sweep_frames: u64,
}
fn bytes(n: u64) -> String {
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
    pub(crate) fn history_settings(&self) -> HistorySettings {
        let mut settings = self.history_preferences
            .get(&self.watch_workspace())
            .cloned()
            .unwrap_or_default();
        if self.target_architecture() != "riscv" { settings.continuous = false; }
        settings
    }
    fn remember_history_settings(&mut self, mut settings: HistorySettings) {
        let key = self.watch_workspace();
        if self.target_architecture() != "riscv" {
            settings.continuous = self.history_preferences.get(&key).is_some_and(|saved| saved.continuous);
        }
        self.history_preferences.insert(key, settings);
    }
    pub(crate) fn history_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.trace_ui.history.inputs.is_some() {
            return;
        }
        let s = self.history_settings();
        self.live.trace_ui.history.inputs = Some(
            [
                (
                    "Core clock in Hz",
                    if s.cpu_hz == 0 {
                        String::new()
                    } else {
                        s.cpu_hz.to_string()
                    },
                ),
                ("Catalog default", s.start_symbol),
                ("Catalog default", s.end_symbol),
                ("Seconds", s.keep_seconds.to_string()),
                ("0: no size limit", s.keep_mb.to_string()),
            ]
            .map(|(label, value)| {
                cx.new(|cx| {
                    let mut input = InputState::new(window, cx).placeholder(label);
                    input.set_value(value, window, cx);
                    input
                })
            }),
        );
        if let Some(inputs) = self.live.trace_ui.history.inputs.clone() {
            self.live.trace_ui.history.subscriptions = inputs.iter().map(|input| {
                cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                        let previous = this.history_settings();
                        match this.save_history_fields(cx) {
                            Ok(settings) if settings.cpu_hz != previous.cpu_hz
                                || settings.start_symbol != previous.start_symbol
                                || settings.end_symbol != previous.end_symbol
                                || settings.keep_seconds != previous.keep_seconds
                                || settings.keep_mb != previous.keep_mb => this.apply_history_settings(cx),
                            Err(error) => { this.live.snapshot.record_error(error); cx.notify(); }
                            _ => {}
                        }
                    }
                })
            }).collect();
        }
    }
    pub(crate) fn restore_history(&mut self, cx: &mut Context<Self>) {
        if self.recordings.active() { return; }
        if !self.target_feature_visible("etm") { return; }
        let Some(connection) = &self.live.snapshot.connection else {
            self.live.trace_ui.history.restored = None;
            return;
        };
        let key = (connection.session_id().to_owned(), connection.incarnation());
        if self.live.trace_ui.history.restored.as_ref() == Some(&key) { return; }
        self.live.trace_ui.history.restored = Some(key);
        let settings = self.history_settings();
        if settings.enabled {
            self.command(Command::History(H::SetFollow(settings.follow)), cx);
            self.command(Command::History(H::Configure(Some(settings))), cx);
        }
    }
    fn apply_history_settings(&mut self, cx: &mut Context<Self>) {
        self.save_layout();
        if self.live.snapshot.connection.is_some() {
            let settings = self.history_settings();
            self.history_action(H::Configure(settings.enabled.then_some(settings)), cx);
        }
        cx.notify();
    }
    pub(crate) fn history_action(&mut self, mut action: H, cx: &mut Context<Self>) {
        let selected_action = match &action { H::Inspect { action, .. } => action.as_ref(), _ => &action };
        if matches!(selected_action, H::SelectInvocation(_)) {
            self.live.trace_ui.history.analysis.selection = None;
        }
        if matches!(selected_action,H::SelectInvocation(_) | H::SelectFunction { .. } | H::Open(_) | H::Follow) {
            self.live.trace_ui.history.selection_cleared=false;
        }
        if matches!(action, H::Open(_) | H::Follow) {
            self.return_to_live_code(cx);
            self.live.trace_ui.history.graph = None;
        }
        if action.is_inspection() {
            let Some(recording) = self.live.snapshot.history.selected.clone() else { return };
            action = action.for_recording(recording);
        }
        self.command(Command::History(action), cx);
    }
    fn save_history_fields(&mut self, cx: &App) -> Result<HistorySettings, String> {
        let mut s = self.history_settings();
        if let Some(inputs) = &self.live.trace_ui.history.inputs {
            let clock = inputs[0].read(cx).value();
            s.cpu_hz = if clock.trim().is_empty() {
                0
            } else {
                clock
                    .trim()
                    .parse()
                    .map_err(|_| "Enter a whole core clock rate in Hz")?
            };
            s.start_symbol = inputs[1].read(cx).value().to_string();
            s.end_symbol = inputs[2].read(cx).value().to_string();
            s.keep_seconds = inputs[3].read(cx).value().trim().parse()
                .map_err(|_| "Enter the rolling live history duration in seconds (1–3600)")?;
            s.keep_mb = inputs[4].read(cx).value().trim().parse()
                .map_err(|_| "Enter the live history disk budget in MiB (0 for no size limit)")?;
            if !(1..=3600).contains(&s.keep_seconds) || s.keep_mb > 1_048_576 {
                return Err("Live history requires 1–3600 seconds and a disk budget of 0–1048576 MiB".into());
            }
        }
        self.remember_history_settings(s.clone());
        self.save_layout();
        Ok(s)
    }
    pub(crate) fn history_controls(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let state = self.live.snapshot.history.clone();
        let riscv = self.target_architecture() == "riscv";
        let mut card = div()
            .min_w_0()
            .w_full()
            .flex()
            .flex_col()
            .gap(sp(6.))
            .p(sp(8.))
            .border_1()
            .border_color(p.border);
        let settings = self.history_settings();
        let enabled = settings.enabled;
        card = card.child(checkbox("history-enabled", if riscv { "Enable N-Trace" } else { "Enable ETM" }, enabled, p)
            .on_click(cx.listener(move |this, _, _, cx| {
                match if enabled { Ok(this.history_settings()) } else { this.save_history_fields(cx) } {
                    Ok(mut settings) => {
                        settings.enabled = !enabled;
                        let follow = settings.follow;
                        this.remember_history_settings(settings);
                        if !enabled {
                            this.reveal_panel(PanelKind::EtmHistory, cx);
                            this.history_action(H::SetFollow(follow), cx);
                        }
                        this.apply_history_settings(cx);
                    }
                    Err(error) => { this.live.snapshot.record_error(error); cx.notify(); }
                }
            })));
        card = card.child(div().text_color(p.text_dim).child(if riscv && settings.continuous {
            "Decode N-Trace while the core runs. Enabling arms automatically; disabling releases capture at the next halt."
        } else {
            "Capture the on-chip instruction window at the selected stops. Enabling arms capture automatically; disabling releases it at the next halt."
        }));
        if riscv {
            let mut modes = div().flex().gap(sp(4.)).items_center().child("Capture");
            for (continuous, label) in [(false, "At stops"), (true, "Continuous")] {
                modes = modes.child(button(if continuous { "history-continuous" } else { "history-at-stops" }, label, p)
                    .when(settings.continuous == continuous, |button| button.bg(p.surface_3))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match this.save_history_fields(cx) {
                            Ok(mut settings) => {
                                settings.continuous = continuous;
                                this.remember_history_settings(settings);
                                this.apply_history_settings(cx);
                            }
                            Err(error) => { this.live.snapshot.record_error(error); cx.notify(); }
                        }
                    })));
            }
            card = card.child(modes);
        }
        if state.configuration_pending {
            card = card.child(div().text_color(p.text_dim).child("Applying settings when the target is paused and the current capture finishes…"));
        }
        if let Some(status) = &state.status {
            let n = &status.native;
            card = card.child(
                div()
                    .text_color(if n.available { p.text_dim } else { p.warn })
                    .child(format!(
                        "{} · {} · {} buffer · {} used{}",
                        n.state,
                        n.sink.kind,
                        bytes(n.buffer.capacity as u64),
                        bytes(n.buffer.bytes_used as u64),
                        if n.buffer.wrapped { " · wrapped" } else { "" }
                    )),
            );
            if let Some(error) = &n.error {
                card = card.child(div().text_color(p.warn).child(error.clone()));
            }
            if status.owned && n.state == "off" {
                card = card.child(
                    div()
                        .text_color(p.warn)
                        .child("Capture stopped. Disable and enable instruction trace to retry."),
                );
            }
            if n.policies.requires_elf_reservation {
                card=card.child(div().text_color(p.text_dim).child("ETR requires a buffer reserved by the loaded ELF. Use both boundary symbols, or leave both blank for the target defaults."));
            }
        } else {
            card =
                card.child(div().text_color(p.text_faint).child(
                    "Enable instruction trace to detect the target's trace sink and buffer.",
                ));
        }
        if let Some(inputs) = &self.live.trace_ui.history.inputs {
            let mut fields = div().flex().flex_wrap().gap(sp(6.));
            for (i, label) in [
                "Core Hz",
                "ETR start symbol",
                "ETR end symbol",
                "Rolling history (s)",
                "Disk budget (MiB)",
            ]
            .iter()
            .enumerate()
            {
                if (riscv && (1..=2).contains(&i)) || (i >= 3 && !(riscv && settings.continuous)) {
                    continue;
                }
                fields = fields.child(
                    div()
                        .w(sp(if i == 0 { 125. } else { 170. }))
                        .child(
                            div()
                                .text_color(p.text_faint)
                                .text_size(sp(10.))
                                .child(*label),
                        )
                        .child(Input::new(&inputs[i]).small()),
                );
            }
            card = card.child(fields);
        }
        let settings = self.history_settings();
        if !riscv {
            let mut sinks = div().flex().gap(sp(4.)).items_center().child("Sink");
            for (label, sink) in [("Auto", Sink::Auto), ("ETF", Sink::Etf), ("ETR", Sink::Etr)] {
                let selected =
                    std::mem::discriminant(&settings.sink) == std::mem::discriminant(&sink);
                sinks = sinks.child(
                    button(
                        SharedString::from(format!("history-sink-{label}")),
                        label,
                        p,
                    )
                    .when(selected, |b| b.bg(p.surface_3))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Ok(mut s) = this.save_history_fields(cx) {
                            s.sink = sink;
                            this.remember_history_settings(s);
                            this.apply_history_settings(cx);
                        }
                        cx.notify();
                    })),
                );
            }
            card = card.child(sinks);
        }
        let mut triggers = div().flex().flex_wrap().gap(sp(4.));
        for (id, label, on) in [
            (0, "Pause", settings.pause),
            (1, "Breakpoint", settings.breakpoint),
            (2, if riscv { "Trap" } else { "Fault" }, settings.fault),
            (3, "Every halt", settings.every_halt),
            (4, "Timestamps", settings.timestamps),
            (5, "Stop when full", settings.stop_when_full),
        ] {
            if id >= 4 && !riscv {
                continue;
            }
            if riscv && settings.continuous && id != 4 { continue; }
            triggers = triggers.child(
                checkbox(
                    SharedString::from(format!("history-toggle-{id}")),
                    label,
                    on,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Ok(mut s) = this.save_history_fields(cx) {
                        match id {
                            0 => s.pause = !s.pause,
                            1 => s.breakpoint = !s.breakpoint,
                            2 => s.fault = !s.fault,
                            3 => s.every_halt = !s.every_halt,
                            4 => s.timestamps = !s.timestamps,
                            _ => s.stop_when_full = !s.stop_when_full,
                        };
                        this.remember_history_settings(s);
                        this.apply_history_settings(cx);
                    }
                    cx.notify();
                })),
            );
        }
        card = card
            .child(triggers)
            .child(div().text_color(p.text_faint).child(if riscv {
            if settings.continuous {
                "Rolling live history discards older data at the selected limits. Stops finish the current window without taking separate snapshots."
            } else {
                "Circular mode keeps the latest on-chip window. Every halt also captures steps and watchpoints."
            }
        } else {
            "Every halt captures pauses, breakpoints, faults, steps, and watchpoints. Changes apply at the next halt."
        }));
        if riscv && settings.continuous {
            card = card.child(div().text_color(p.text_dim).child("Continuous history can be reopened from its recording. Debug Timeline replay currently supports captures at stops."));
        }
        let follow = if self.live.snapshot.connection.is_some() { state.follow } else { settings.follow };
        card = card.child(checkbox("history-follow", "Show newest capture automatically", follow, p)
            .on_click(cx.listener(move |this, _, _, cx| {
                let mut settings = this.history_settings();
                settings.follow = !follow;
                this.remember_history_settings(settings);
                this.save_layout();
                this.history_action(H::SetFollow(!follow), cx);
            })))
            .child(div().text_color(p.text_faint).child("Display only; capture triggers are unchanged. Turn off to keep the current capture while inspecting it."));
        if let Some(pending) = &state.pending {
            card = card.child(div().text_color(p.text_dim).child(pending.clone()));
        }
        if let Some(error) = &state.error {
            card = card.child(div().text_color(p.danger).child(error.clone()));
        }
        for event in state.events.iter().rev().take(4) {
            card = card.child(
                div()
                    .text_ellipsis()
                    .text_color(if event.error.is_some() {
                        p.warn
                    } else {
                        p.text_dim
                    })
                    .child(format!(
                        "Stop {} · {} · {} ms{}",
                        event.stop_id,
                        event.stage,
                        event.capture_ms,
                        event
                            .error
                            .as_ref()
                            .map(|e| format!(" · {e}"))
                            .unwrap_or_default()
                    )),
            );
        }
        card.child(self.history_recordings(p, cx))
            .into_any_element()
    }
    fn history_recordings(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let state = self.live.snapshot.history.clone();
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
