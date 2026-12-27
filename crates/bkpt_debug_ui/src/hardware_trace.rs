// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{workspace::button, DebugWorkspace};
use bkpt_debug_model::{config::CoreRole, RunState};
use bkpt_debug_runtime::{Command, TraceSettings};
use gpui::{prelude::*, *};
use gpui_component::{
    input::{Input, InputState},
    Sizable,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use va_gpui_kit::theme::{sp, Palette, MONO_FONT};

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub(crate) struct TracePreferences(pub BTreeMap<String, BTreeMap<CoreRole, TraceSettings>>);
impl TracePreferences {
    pub fn validate(&self) -> Result<(), String> {
        if self.0.len() > 128
            || self
                .0
                .iter()
                .any(|(root, cores)| root.len() > 8192 || cores.len() > 256)
        {
            return Err("Invalid saved trace workspaces".into());
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct TraceUi {
    pub acquisition: crate::trace_capture::AcquisitionUi,
    pub history: crate::history::HistoryUi,
    pub controls: std::cell::RefCell<BTreeMap<u64, Entity<crate::trace_controls::ChartControls>>>,
    pub charts: std::cell::RefCell<crate::trace_charts::Charts>,
    pub inputs: BTreeMap<CoreRole, [Entity<InputState>; 3]>,
    pub requested: BTreeMap<CoreRole, (String, u64, u64)>,
    #[cfg(feature = "automation")]
    pub benchmark: Option<Task<()>>,
}
impl TraceUi {
    pub fn reset_session(&mut self) {
        self.acquisition.reset_session();
        self.requested.clear();
        let charts = self.charts.get_mut();
        charts.follow_live();
        charts.cursor = None;
        charts.pinned = false;
        charts.selection = None;
        charts.drag_edge = None;
        charts.message = None;
        #[cfg(feature = "automation")]
        { self.benchmark = None; }
    }
}
impl DebugWorkspace {
    pub(crate) fn trace_settings(&self, role: &CoreRole) -> TraceSettings {
        self.trace_preferences
            .0
            .get(&self.watch_workspace())
            .and_then(|c| c.get(role))
            .cloned()
            .unwrap_or_default()
    }
    pub(crate) fn trace_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history_inputs(window, cx);
        let roles = self
            .live
            .setup
            .as_ref()
            .map(|s| {
                s.session
                    .cores
                    .iter()
                    .map(|c| c.role.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for role in roles {
            if self.live.trace_ui.inputs.contains_key(&role) {
                continue;
            }
            let settings = self.trace_settings(&role);
            let inputs = [
                ("Core Hz", settings.cpu_hz),
                ("Auto from scan", settings.trace_hz),
                ("Auto", settings.swo_hz),
            ]
            .map(|(label, value)| {
                cx.new(|cx| {
                    let mut input = InputState::new(window, cx).placeholder(label);
                    if value > 0 {
                        input.set_value(value.to_string(), window, cx);
                    }
                    input
                })
            });
            self.live.trace_ui.inputs.insert(role, inputs);
        }
    }
    pub(crate) fn sync_resources(&mut self, cx: &mut Context<Self>) {
        if self.live.snapshot.busy.is_some() || self.live.setup.as_ref().is_some_and(|s| s.uses_simulator()) {
            return;
        }
        let Some(connection) = &self.live.snapshot.connection else {
            self.live.trace_ui.requested.clear();
            return;
        };
        let roles: Vec<_> = connection
            .cores()
            .iter()
            .filter(|(role, c)| c.state == RunState::Halted
                && self.live.snapshot.controls.cores.get(*role)
                    .is_some_and(|control| control.pending.is_none() && !control.needs_refresh))
            .map(|(r, c)| {
                (
                    r.clone(),
                    (
                        connection.session_id().to_owned(),
                        c.state_revision,
                        self.live
                            .snapshot
                            .breakpoint_revisions
                            .get(r)
                            .copied()
                            .unwrap_or(0),
                    ),
                )
            })
            .collect();
        for (role, key) in roles {
            if self.live.trace_ui.requested.get(&role) != Some(&key)
                || (!self.live.snapshot.resources.contains_key(&role)
                    && self
                        .live
                        .snapshot
                        .live_watches
                        .get(&role)
                        .is_none_or(|w| !w.pending))
            {
                self.live.trace_ui.requested.insert(role.clone(), key);
                self.command(Command::ReadResources(role), cx);
            }
        }
    }
    pub(crate) fn apply_trace_settings(&mut self, role: CoreRole, cx: &mut Context<Self>) {
        if self.recordings.active() {
            self.recordings.error = Some("Close replay before changing trace acquisition.".into());
            cx.notify();
            return;
        }
        let Some(inputs) = self.live.trace_ui.inputs.get(&role) else {
            return;
        };
        let parsed: Result<Vec<u32>, _> = inputs
            .iter()
            .map(|i| { let text=i.read(cx).value(); let text=text.trim(); if text.is_empty() { Ok(0) } else { text.parse::<u32>() } })
            .collect();
        let values = match parsed {
            Ok(v) => v,
            Err(_) => {
                self.live.snapshot.record_error("Enter whole clock rates in Hz.".into());
                cx.notify();
                return;
            }
        };
        let settings = TraceSettings {
            cpu_hz: values[0],
            trace_hz: values[1],
            swo_hz: values[2],
        };
        if let Some(setup) = &self.live.setup {
            if let Err(error) = bkpt_debug_runtime::trace_setup(&settings, setup, self.live.snapshot.scan.as_ref(), &role) {
                self.live.snapshot.record_error(error);
                cx.notify();
                return;
            }
        }
        self.trace_preferences
            .0
            .entry(self.watch_workspace())
            .or_default()
            .insert(role.clone(), settings.clone());
        self.save_layout();
        let watches = self.symbol_watch_intents(&role);
        self.command(
            Command::ConfigureTrace {
                role,
                settings,
                watches,
            },
            cx,
        );
    }
    pub(crate) fn hardware_trace_view(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.capture_inputs(window, cx);
        let mut body = div()
            .id("hardware-trace-body")
            .flex_1()
            .min_w_0()
            .w_full()
            .min_h_0()
            .overflow_y_scroll()
            .p(sp(10.))
            .flex()
            .flex_col()
            .gap(sp(10.))
            .bg(p.well)
            .text_size(sp(11.5));
        let hardware_trace = self.target_feature_visible("hardware_trace");
        let instruction_trace = self.target_feature_visible("etm");
        let etm = instruction_trace && (self.live.trace_ui.acquisition.etm_tab || !hardware_trace);
        let mut tabs = div().flex().gap(sp(8.)).border_b_1().border_color(p.border).pb(sp(6.));
        for (selected, label, id) in [(false, "ITM & DWT", "trace-tab-dwt"), (true, "Instruction trace setup", "trace-tab-etm")] {
            if (selected && !instruction_trace) || (!selected && !hardware_trace) { continue; }
            tabs = tabs.child(button(id, label, p).when(etm == selected, |tab| tab.bg(p.surface_hover).text_color(p.accent))
                .on_click(cx.listener(move |this, _, _, cx| { this.live.trace_ui.acquisition.etm_tab = selected; this.discover_history(cx); cx.notify(); })));
        }
        if !etm {
            tabs = tabs.child(crate::trace_capture::trace_help("dwt-help",
                "DWT observes CPU access at the exact address. DMA and writes through other registers can be invisible. Halt watchpoints and data trace share slots. Pause to configure, then continue to capture."));
        }
        body = body.child(tabs);
        if etm {
            return body.child(self.history_setup(p, cx)).into_any_element();
        }
        let Some(setup) = &self.live.setup else {
            return body
                .child("Configure a session in Setup.")
                .into_any_element();
        };
        for core in &setup.session.cores {
            let role = core.role.clone();
            let state = self.live.snapshot.live_watches.get(&role);
            let inventory = self.live.snapshot.resources.get(&role);
            let running = self
                .live
                .snapshot
                .connection
                .as_ref()
                .and_then(|c| c.cores().get(&role))
                .is_some_and(|c| c.state == RunState::Running);
            let mut card = div()
                .flex()
                .flex_col()
                .gap(sp(5.))
                .p(sp(8.))
                .border_1()
                .border_color(p.border);
            let refresh = role.clone();
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(sp(8.))
                    .child(div().flex_1().text_color(p.text).child(format!("{} · {}", core.label, role.0)))
                    .when(!setup.uses_simulator(), |row| row.child(
                        button(
                            SharedString::from(format!("resource-refresh-{}", role.0)),
                            "Refresh resources",
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.command(Command::ReadResources(refresh.clone()), cx)
                        })),
                    )),
            );
            if let Some(error) = state.and_then(|state| state.request_error.as_ref().or(state.capture_error.as_ref())
                        .or(state.error.as_ref().filter(|_| state.cleanup_uncertain))) {
                card = card.child(div().text_color(p.danger).child(error.clone()));
                if self.probe_selected_core_available() && setup.local.cores.get(&role).and_then(|binding| binding.endpoint.as_deref()) != Some("default") {
                    let routing_role = role.clone();
                    card = card.child(div().text_color(p.text_dim).child("This session uses an explicit access path. If its trace route is unavailable, disconnect and choose Automatic under Setup > Debug > CPUs & firmware > Advanced connection."))
                        .child(button(SharedString::from(format!("trace-core-routing-{}", role.0)), "Core routing in Setup…", p)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.live.target_section = Some(crate::live_targets::TargetSection::Cores);
                                this.live.advanced_core_connections.insert(routing_role.clone());
                                this.reveal_panel(crate::PanelKind::Targets, cx);
                            })));
                }
            }
            if let Some(reason) = state.and_then(|state| state.capture_reason.as_ref()) {
                card = card.child(div().text_color(p.text_dim).child(reason.clone()));
            }
            card = card.child(self.capture_form(&role, p, cx));
            if setup.uses_simulator() {
                card = card.child(div().text_color(p.text_dim).child("Simulated targets have no physical breakpoint or data watchpoint inventory."));
            } else if let Some(resources) = inventory.and_then(|i| i.resources.as_ref()) {
                card = card.child(div().text_color(p.text_dim).child(format!(
                    "Breakpoints {}/{} · Data slots {}/{} — {} halt · {} trace{}",
                    resources.fpb.used,
                    resources.fpb.total,
                    resources.dwt.used,
                    resources.dwt.total,
                    resources.dwt.halt_used,
                    resources.dwt.trace_used,
                    if running { " · last halt" } else { "" }
                )));
                for slot in resources.fpb.slots.iter().chain(resources.dwt.slots.iter()) {
                    card = card.child(div().font_family(MONO_FONT).text_color(p.text_dim).child(
                        format!(
                            "{} · {} · {} · {} · {} bytes · {}",
                            slot.slot + 1,
                            slot.owner,
                            slot.purpose,
                            slot.address,
                            slot.size,
                            slot.name.as_deref().unwrap_or(&slot.access)
                        ),
                    ));
                }
            } else {
                let reason = inventory
                    .and_then(|r| r.error.as_deref())
                    .unwrap_or(if running {
                        "Pause this core to read current resource usage."
                    } else {
                        "Attach and pause this core to discover resource usage."
                    });
                card = card.child(div().text_color(p.text_dim).child(reason.to_owned()));
            }
            let mode = self.capture_draft(&role).mode;
            let hardware_watches = self.symbol_watch_intents(&role)
                .iter().any(|watch| watch.enabled && watch.source.hardware());
            if hardware_watches && matches!(mode, bkpt_debug_runtime::CaptureMode::Sampling | bkpt_debug_runtime::CaptureMode::Probe) {
                card = card.child(div().text_color(p.warn)
                    .child("Select On-chip trace to use data watches."));
            }
            if mode == bkpt_debug_runtime::CaptureMode::Probe {
                let apply = role.clone();
                card = card.child(button(SharedString::from(format!("trace-apply-{}", role.0)), "Apply settings", p)
                    .on_click(cx.listener(move |this, _, _, cx| this.apply_capture(apply.clone(), cx))));
            } else if mode != bkpt_debug_runtime::CaptureMode::Off || hardware_watches {
                let requested = self.trace_settings(&role);
                card = card.child(div().text_color(p.text_faint).child("TRACE PORT & CLOCKS"));
                match bkpt_debug_runtime::trace_setup(&requested, setup, self.live.snapshot.scan.as_ref(), &role) {
                    Ok(clocks) => card = card.child(div().text_color(p.text_dim).child(format!("Trace source {} Hz · SWO {} Hz{}", clocks.trace_hz, clocks.swo_hz, if requested.swo_hz == 0 { " · auto" } else { "" }))),
                    Err(reason) => card = card.child(div().text_color(p.warn).child(reason)),
                }
                if let Some(limit) = self.live.snapshot.scan.as_ref().and_then(|s| s.hardware.probe_swo_max_hz) {
                    card = card.child(div().text_color(p.text_dim).child(format!("Probe limit {limit} Hz · Blank Trace and SWO use auto.")));
                }
                if let Some(inputs) = self.live.trace_ui.inputs.get(&role) {
                    let mut clocks = div().flex().flex_wrap().items_center().gap(sp(6.));
                    for (input, label) in inputs.iter().zip(["Core Hz", "Trace Hz", "SWO Hz"]) {
                        clocks = clocks.child(
                            div()
                                .flex()
                                .flex_col()
                                .w(sp(110.))
                                .child(
                                    div()
                                        .text_color(p.text_faint)
                                        .text_size(sp(10.))
                                        .child(label),
                                )
                                .child(Input::new(input).small()),
                        );
                    }
                    let apply = role.clone();
                    clocks = clocks.child(
                        button(
                            SharedString::from(format!("trace-apply-{}", role.0)),
                            if mode == bkpt_debug_runtime::CaptureMode::Off {
                                "Apply & enable data watches only"
                            } else {
                                "Apply settings"
                            },
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.apply_trace_clocks(apply.clone(), cx)
                        })),
                    );
                    card = card.child(clocks);
                }
            }
            if let Some(profile) = state.and_then(|state| state.profile.as_ref()) {
                card = card.child(div().text_color(p.text_dim).child(format!("Probe capture: {} · {} delivered samples", profile.state, profile.samples)));
            }
            if let Some(activity) = state.and_then(|s| s.hardware.as_ref()) {
                card = card.child(div().text_color(p.accent).child(format!(
                "SWO capture: {} · {} samples",
                    activity.state, activity.samples
                )));
                if let Some(trace) = &activity.trace {
                    let health_color = crate::trace_capture::capture_health_color(state, p);
                    card = card.child(div().text_color(health_color).child(format!(
                        "SWO {} Hz · source {} · {} bytes · dropped {}",
                        trace.applied_swo_hz,
                        trace.clock_core_id,
                        trace.native_bytes,
                        trace.native_dropped
                    )));
                    for watch in &trace.applied_watches {
                        card = card.child(div().text_color(p.text_dim).child(format!(
                            "DWT {} · {} · {}",
                            watch.comparator + 1,
                            watch.watch.name,
                            watch.watch.addr
                        )));
                    }
                    if let Some(h) = &trace.decoder_health {
                        card=card.child(div().text_color(health_color).child(format!("{:.0} B/s · {:.1}% · overflow {} · rejected {} · clipped {} · resync {} · corrupt {}",h.bytes_per_s,h.share_pct,h.overflows,h.rejected,h.clipped,h.resyncs,h.corrupt_bytes)));
                    }
                    if let Some(warning) = crate::trace_capture::capture_health_warning(state) {
                        card = card.child(div().text_color(p.danger).child(warning));
                    }
                    card = card.child(
                        div()
                            .text_color(p.text_faint)
                            .text_ellipsis()
                            .child(format!("Recording: {}", trace.recording.display())),
                    );
                }
            }
            body = body.child(card);
        }
        body.into_any_element()
    }
}
