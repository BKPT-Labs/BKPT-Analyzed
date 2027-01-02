// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    DebugWorkspace, PanelInstance,
    workspace::{button, checkbox},
};
use bkpt_debug_model::config::CoreRole;
use bkpt_debug_runtime::{
    Command, DebugActor, FAULT_CLASSES, FaultCommand, FaultReport, HaltContext, Snapshot,
};
use gpui::{prelude::*, *};
use gpui_component::{Disableable, tooltip::Tooltip};
use va_gpui_kit::theme::{Palette, sp};

pub(super) fn new_catch(previous: &Snapshot, current: &Snapshot) -> Option<CoreRole> {
    current.faults.iter().find_map(|(role, state)| {
        let capture = state.capture.as_ref()?;
        let old = previous.faults.get(role).and_then(|s| s.capture.as_ref());
        (capture.evidence
            && capture.report.caught == "vector-catch"
            && capture.current(current.connection.as_ref())
            && old.is_none_or(|old| {
                old.context.session != capture.context.session
                    || old.context.endpoint != capture.context.endpoint
                    || old.context.stop_id != capture.context.stop_id
            }))
        .then(|| role.clone())
    })
}

fn register_name(group: &str) -> &str {
    match group {
        "MMFSR" | "BFSR" | "UFSR" => "CFSR",
        name => name,
    }
}

pub(super) fn card(p: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .min_w_0()
        .rounded(sp(6.))
        .border_1()
        .border_color(p.border)
        .bg(p.surface)
        .p(sp(8.))
        .gap(sp(5.))
}

fn fact(label: &str, value: impl Into<String>, p: &Palette) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(sp(2.))
        .p(sp(5.))
        .bg(p.surface_2)
        .child(
            div()
                .text_size(sp(10.))
                .text_color(p.text_dim)
                .child(label.to_uppercase()),
        )
        .child(value.into())
}

fn register_row(name: &str, value: &str, p: &Palette) -> Div {
    div()
        .flex()
        .gap(sp(8.))
        .font_family(va_gpui_kit::theme::MONO_FONT)
        .child(
            div()
                .w(sp(64.))
                .text_color(p.text_dim)
                .child(name.to_owned()),
        )
        .child(value.to_owned())
}

fn breakdown(report: &FaultReport, role: &CoreRole, register: &str, p: &Palette) -> Div {
    let raw = if register == "XPSR" {
        report.frame.xpsr.as_deref()
    } else {
        report
            .raw
            .get(&register.to_ascii_lowercase())
            .map(String::as_str)
    }
    .unwrap_or("Unavailable");
    register_fields(role, register, raw, report.arch.profile.as_deref().unwrap_or(""),
        report.arch.security == Some(true), report.arch.fpu == Some(true), None, p)
}

pub(super) fn register_field(label: String, changed_id: Option<String>, p: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(sp(2.))
        .p(sp(3.))
        .when(changed_id.is_some(), |d| d.bg(p.warn_soft).text_color(p.warn))
        .child(
            div()
                .font_family(va_gpui_kit::theme::MONO_FONT)
                .font_weight(FontWeight::SEMIBOLD)
                .when_some(changed_id, |d, id| d.debug_selector(move || id))
                .child(label),
        )
}

pub(super) fn register_fields(
    role: &CoreRole, register: &str, raw: &str, profile: &str, security: bool, fpu: bool, changes: Option<u32>, p: &Palette,
) -> Div {
    let value = bkpt_debug_runtime::parse_address(raw).and_then(|v| u32::try_from(v).ok());
    let mut body = card(p).child(
        div()
            .font_weight(FontWeight::SEMIBOLD)
            .child(format!("{register}   {raw}")),
    );
    let fields = if let Some((name, address, fields)) = crate::fault_registers::register(register) {
        body = body.child(format!("{name}  ·  {address}"));
        fields
    } else {
        &[]
    };
    let mut unnamed = changes.unwrap_or_default();
    for &(low, high, name, desc, feature) in fields {
        if register == "CFSR" && matches!(low, 0 | 8 | 16) {
            body = body.child(div().mt(sp(4.)).text_color(p.text_dim).child(match low {
                0 => "MMFSR  ·  MemManage",
                8 => "BFSR  ·  BusFault",
                _ => "UFSR  ·  UsageFault",
            }));
        }
        let supported = match feature {
            "Mainline" => matches!(profile, "armv7-m" | "armv8-m-mainline"),
            "Armv8-M Mainline" => profile == "armv8-m-mainline",
            "Armv8-M" => profile.starts_with("armv8-m"),
            "Armv7-M / Armv8-M" => profile == "armv7-m" || profile.starts_with("armv8-m"),
            "Security" => security,
            "FPU" => fpu,
            _ => true,
        };
        let decoded = value.map(|v| crate::fault_registers::field_value(v, low, high));
        let mask = crate::fault_registers::field_value(u32::MAX, low, high) << low;
        let changed = unnamed & mask != 0;
        unnamed &= !mask;
        let active = decoded.is_some_and(|v| v != 0) && (supported || profile.is_empty());
        let bits = if low == high {
            format!("[{low}]")
        } else {
            format!("[{high}:{low}]")
        };
        let field_id = format!("fault-field-{}-{register}-{name}", role.0);
        let value = match decoded {
            Some(value) if low == high => value.to_string(),
            Some(value) => format!("0x{value:X}"),
            None => "?".to_owned(),
        };
        let changed_id = changed.then(|| format!("changed-field-{}-{register}-{name}", role.0));
        body = body.child(
            register_field(format!("{bits} {name} = {value}"), changed_id, p)
                .debug_selector(move || field_id.into())
                .when(active && !changed, |d| d.bg(p.accent_soft))
                .when(!supported && !profile.is_empty(), |d| d.opacity(0.48))
                .child(
                    div()
                        .text_color(p.text_dim)
                        .child(desc)
                        .when(!feature.is_empty(), |d| d.child(format!("  ·  {feature}"))),
                ),
        );
    }
    if let Some(value) = value {
        while unnamed != 0 {
            let bit = unnamed.trailing_zeros();
            unnamed &= unnamed - 1;
            body = body.child(div().bg(p.warn_soft).text_color(p.warn)
                .child(format!("[{bit}] = {}", (value >> bit) & 1)));
        }
    }
    body
}

pub(crate) struct RegisterSelection {
    pub name: String,
    from_raw: bool,
}

impl DebugWorkspace {
    fn fault_card(
        &self,
        role: &CoreRole,
        section: &'static str,
        title: &str,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> (Div, bool) {
        let key = (role.clone(), section);
        let default_open = !matches!(section, "stacked" | "live");
        let expanded = default_open != self.fault_card_toggles.contains(&key);
        let arrow = if expanded { "▾" } else { "▸" };
        let heading = button(
            SharedString::from(format!("fault-card-{}-{section}", role.0)),
            format!("{arrow}  {}", title.to_uppercase()),
            p,
        )
        .w_full()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text_dim)
        .on_click(cx.listener(move |this, _, _, cx| {
            if !this.fault_card_toggles.remove(&key) {
                this.fault_card_toggles.insert(key.clone());
            }
            cx.notify();
        }));
        (card(p).child(heading), expanded)
    }

    fn toggle_raw_register(&mut self, role: &CoreRole, name: &str) {
        if self
            .fault_registers
            .get(role)
            .is_some_and(|s| s.name == name && s.from_raw)
        {
            self.fault_registers.remove(role);
        } else {
            self.fault_registers.insert(
                role.clone(),
                RegisterSelection {
                    name: name.into(),
                    from_raw: true,
                },
            );
        }
    }

    fn register_detail(
        &self,
        report: &FaultReport,
        role: &CoreRole,
        name: &str,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let details = breakdown(report, role, name, p);
        let fields_id = SharedString::from(format!("fault-register-fields-{}-{name}", role.0));
        let role = role.clone();
        div()
            .flex()
            .flex_col()
            .child(
                button(
                    SharedString::from(format!("fault-close-{}", role.0)),
                    "Close register",
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.fault_registers.remove(&role);
                    cx.notify();
                })),
            )
            .child(
                div()
                    .id(fields_id)
                    .max_h(sp(220.))
                    .overflow_y_scroll()
                    .child(details),
            )
    }
    pub(super) fn fault_analyzer(
        &self,
        panel: PanelInstance,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut body = div()
            .id(("fault-analyzer", panel.id.0))
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(sp(8.))
            .p(sp(10.))
            .bg(p.well)
            .text_color(p.text)
            .text_size(sp(12.));
        let Some(input) = self.live.inputs.get(&panel.id) else {
            return body
                .child("Configure a target in Setup or open a session recording.")
                .into_any_element();
        };
        let role = &input.selection.core_role;
        let snapshot = &self.live.snapshot;
        let state = snapshot.faults.get(role);
        let capture = state.and_then(|s| s.capture.as_deref());
        if let Some(capture) = capture {
            let arch = &capture.report.arch;
            let mut chips = vec![arch.core.as_deref(), arch.profile.as_deref()];
            if arch.fpu == Some(true) {
                chips.push(Some("FPU"));
            }
            if arch.security == Some(true) {
                chips.push(Some("Security"));
            }
            body = body.child(
                div().text_color(p.text_dim).child(
                    chips
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join("  ·  "),
                ),
            );
            if !capture.current(snapshot.connection.as_ref()) {
                body = body.child(
                    div()
                        .text_color(p.warn)
                        .child("Stale report from a previous halt"),
                );
            }
        }
        if !self.recordings.active() {
            let halt = snapshot
                .connection
                .as_ref()
                .and_then(|connection| HaltContext::capture(connection, role));
            let available = halt.is_some()
                && state.is_none_or(|s| s.pending.is_none())
                && snapshot.busy.is_none();
            let analyze = button(
                SharedString::from(format!("fault-analyze-{}", role.0)),
                "Analyze now",
                p,
            );
            let supports_analysis = snapshot
                .toolkit_operations
                .iter()
                .any(|op| op.name == "fault.analyze");
            let analyze =
                if let Some(halt) = halt.clone().filter(|_| available && supports_analysis) {
                    analyze.on_click(cx.listener(move |this, _, _, cx| {
                        this.command(Command::Fault(halt.clone(), FaultCommand::Analyze), cx)
                    }))
                } else {
                    let reason = if supports_analysis {
                        "Wait for a halted target."
                    } else {
                        "Toolkit does not advertise fault analysis."
                    };
                    analyze
                        .opacity(0.55)
                        .tooltip(move |window, cx| Tooltip::new(reason).build(window, cx))
                };
            body = body.child(div().flex().child(analyze));
            let config = state.and_then(|s| s.configuration.as_deref());
            let mut controls = div().flex().flex_wrap().gap(sp(4.));
            for &(token, label) in FAULT_CLASSES {
                let checked =
                    config.is_some_and(|c| c.enabled_classes.iter().any(|class| class == token));
                let supported =
                    config.is_some_and(|c| c.supported_classes.iter().any(|class| class == token));
                let can_edit =
                    available && supported && snapshot.control.driver == DebugActor::Human;
                let reason = if config.is_none() {
                    "Catch capabilities are available after the target halts."
                } else if !supported {
                    "Toolkit reports that this core does not support this catch class."
                } else if snapshot.control.driver != DebugActor::Human {
                    "Take control of the session to change fault catches."
                } else {
                    "Change vector catch on the halted target."
                };
                let control = checkbox(
                    SharedString::from(format!("fault-catch-{}-{token}", role.0)),
                    label,
                    checked,
                    p,
                )
                .disabled(!can_edit)
                .tooltip(move |window, cx| Tooltip::new(reason).build(window, cx));
                let control = if let (Some(halt), Some(config)) =
                    (halt.clone().filter(|_| can_edit), config)
                {
                    let mut next = config.enabled_classes.clone();
                    if checked {
                        next.retain(|class| class != token);
                    } else {
                        next.push(token.to_owned());
                    }
                    control.on_click(cx.listener(move |this, _, _, cx| {
                        this.command(
                            Command::Fault(halt.clone(), FaultCommand::Configure(next.clone())),
                            cx,
                        )
                    }))
                } else {
                    control
                };
                controls = controls.child(control);
            }
            body = body.child(controls);
        }
        if let Some(error) = state.and_then(|s| s.error.as_ref()) {
            body = body.child(error.clone());
        }
        let Some(capture) = capture else {
            let message = if self.recordings.active() {
                "No fault report was captured for this stop."
            } else {
                "Waiting for a fault. Analyze now reads the halted target."
            };
            return body
                .child(div().text_color(p.text_dim).child(message))
                .into_any_element();
        };
        let report = &capture.report;
        let frame = &report.frame;
        let verdict = if capture.evidence {
            report.root_cause.as_str()
        } else {
            "No fault evidence at this halt"
        };
        let unknown = "Unavailable";
        let selected = self.fault_registers.get(role);
        let (mut summary, open) = self.fault_card(role, "summary", &report.exception.name, p, cx);
        if open {
            summary = summary.child(
                div()
                    .text_size(sp(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if capture.evidence { p.danger } else { p.text })
                    .child(verdict.to_owned()),
            );
            let resolution = |address: Option<&str>, function: Option<&str>| {
                [address, function]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join("  ")
            };
            let cause = report
                .faults
                .iter()
                .map(|f| f.bit.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            for (a, av, b, bv) in [
                (
                    "Exception",
                    format!("#{} {}", report.exception.number, report.exception.name),
                    "Cause",
                    if cause.is_empty() {
                        unknown.into()
                    } else {
                        cause
                    },
                ),
                (
                    "Escalated",
                    if report.escalated { "Yes" } else { "No" }.into(),
                    "Caught by",
                    report.capture_label().into(),
                ),
                (
                    "Recovered PC",
                    resolution(frame.pc.as_deref(), capture.pc_function.as_deref()),
                    "Recovered LR",
                    resolution(frame.lr.as_deref(), capture.lr_function.as_deref()),
                ),
                (
                    "Stacked xPSR",
                    frame.xpsr.as_deref().unwrap_or(unknown).into(),
                    "Fault address",
                    report.address().map_or_else(
                        || "No valid address".into(),
                        |a| {
                            format!(
                                "{} {a}",
                                report.fault_address.source.as_deref().unwrap_or("")
                            )
                        },
                    ),
                ),
            ] {
                summary = summary.child(
                    div()
                        .flex()
                        .gap(sp(3.))
                        .child(fact(a, if av.is_empty() { unknown.into() } else { av }, p))
                        .child(fact(b, if bv.is_empty() { unknown.into() } else { bv }, p)),
                );
            }
        }
        body = body.child(summary);
        let mut cause_detail = None;
        if !report.faults.is_empty() {
            let (mut status, open) = self.fault_card(
                role,
                "status",
                &format!(
                    "Fault status  ·  {}",
                    report.precision.as_deref().unwrap_or(unknown)
                ),
                p,
                cx,
            );
            if open {
                for flag in &report.faults {
                    let register = register_name(&flag.reg).to_owned();
                    let role = role.clone();
                    status = status.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(sp(8.))
                            .child(
                                button(
                                    SharedString::from(format!(
                                        "fault-bit-{}-{}",
                                        role.0, flag.bit
                                    )),
                                    format!("{}.{}", flag.reg, flag.bit),
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.fault_registers.insert(
                                            role.clone(),
                                            RegisterSelection {
                                                name: register.clone(),
                                                from_raw: false,
                                            },
                                        );
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .flex_grow(1.)
                                    .flex_basis(sp(130.))
                                    .min_w_0()
                                    .child(flag.desc.clone()),
                            ),
                    );
                }
                if let Some(s) = selected.filter(|s| {
                    !s.from_raw && report.raw.contains_key(&s.name.to_ascii_lowercase())
                }) {
                    cause_detail = Some(self.register_detail(report, role, &s.name, p, cx));
                }
            }
            body = body.child(status);
        }
        let same_image = snapshot.connection.as_ref().is_some_and(|connection| {
            connection.session_id() == capture.context.session
                && connection.cores().get(role).is_some_and(|core| {
                    core.endpoint == capture.context.endpoint
                        && core.source_revision == capture.source_revision
                })
        });
        let (mut location, open) = self.fault_card(role, "location", "Where it happened", p, cx);
        if open {
            location = location.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if frame.trust == "good" { p.ok } else { p.warn })
                    .child(format!("Frame trust   {}", frame.trust)),
            );
            for (name, address, function, source, selector) in [
                (
                    "PC",
                    frame.pc.as_deref(),
                    capture.pc_function.as_deref(),
                    capture.pc_source.as_ref(),
                    "fault-open-source",
                ),
                (
                    "LR",
                    frame.lr.as_deref(),
                    capture.lr_function.as_deref(),
                    capture.lr_source.as_ref(),
                    "fault-open-lr",
                ),
            ] {
                let mut row = register_row(name, address.unwrap_or(unknown), p);
                if let Some(source) = source.filter(|_| same_image && frame.trust != "none") {
                    let source = source.clone();
                    let role = role.clone();
                    let endpoint = capture.context.endpoint.clone();
                    let label = format!(
                        "{} ({}:{})",
                        function.unwrap_or(name),
                        source
                            .path
                            .rsplit(['/', '\\'])
                            .next()
                            .unwrap_or(&source.path),
                        source.line
                    );
                    row = row.child(
                        button(
                            SharedString::from(format!("{selector}-{}", role.0)),
                            label,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.recordings.active() {
                                this.open_recorded_source(
                                    bkpt_debug_runtime::recordings::MarkerSource {
                                        file: source.path.clone(),
                                        line: source.line,
                                        frame: None,
                                    },
                                    endpoint.clone(),
                                    cx,
                                );
                            } else {
                                this.navigate_source(role.clone(), source.clone(), 0, cx);
                            }
                        })),
                    );
                } else if let Some(function) = function {
                    row = row.child(function.to_owned());
                }
                location = location.child(row);
            }
            if let Some(addr) = &frame.addr {
                let stack = report
                    .exc_return
                    .stack
                    .as_deref()
                    .unwrap_or("stack")
                    .to_uppercase();
                location = location.child(register_row(&stack, addr, p));
            }
            if let Some(mode) = &report.exc_return.mode {
                let mut detail = format!("Return to {mode} mode");
                if report.exc_return.fp_frame == Some(true) {
                    detail.push_str(" · floating-point frame");
                }
                if report.exc_return.fp_lazy == Some(true) {
                    detail.push_str(" · lazy preservation");
                }
                location = location.child(detail);
            }
            if let Some(value) = &report.exc_return.value {
                location = location.child(register_row("EXC_RETURN", value, p));
            }
            if let Some(note) = &frame.note {
                location = location.child(note.clone());
            }
            location = location.children(report.notes.iter().cloned());
        }
        body = body.child(location).children(cause_detail);
        if !report.raw.is_empty() {
            let (mut raw, open) = self.fault_card(role, "raw", "Fault registers", p, cx);
            if open {
                for (name, value) in &report.raw {
                    let register = name.to_ascii_uppercase();
                    if crate::fault_registers::register(&register).is_none() {
                        raw = raw.child(register_row(&register, value, p));
                        continue;
                    }
                    let role = role.clone();
                    let show = selected.is_some_and(|s| s.from_raw && s.name == register);
                    let owner = role.clone();
                    raw = raw.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(sp(8.))
                            .child(
                                button(
                                    SharedString::from(format!("fault-register-{}-{name}", role.0)),
                                    format!("{}  {register}", if show { "▾" } else { "▸" }),
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.toggle_raw_register(&role, &register);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .font_family(va_gpui_kit::theme::MONO_FONT)
                                    .child(value.clone()),
                            ),
                    );
                    if show {
                        raw = raw.child(self.register_detail(
                            report,
                            &owner,
                            &name.to_ascii_uppercase(),
                            p,
                            cx,
                        ));
                    }
                }
            }
            body = body.child(raw);
        }
        let words = ["r0", "r1", "r2", "r3", "r12"]
            .into_iter()
            .map(|n| (n, frame.words.get(n).and_then(|v| v.as_str())))
            .chain([
                ("lr", frame.lr.as_deref()),
                ("pc", frame.pc.as_deref()),
                ("xpsr", frame.xpsr.as_deref()),
            ])
            .filter_map(|(name, value)| value.map(|value| (name, value)));
        let mut words = words.peekable();
        if words.peek().is_some() {
            let (mut stacked, open) = self.fault_card(
                role,
                "stacked",
                if frame.xpsr.is_some() {
                    "Stacked core registers and xPSR"
                } else {
                    "Stacked core registers"
                },
                p,
                cx,
            );
            if open {
                for (name, value) in words {
                    if name == "xpsr" {
                        let owner = role.clone();
                        stacked = stacked.child(
                            button(
                                SharedString::from(format!("fault-stacked-xpsr-{}", role.0)),
                                format!("xPSR    {value}"),
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.toggle_raw_register(&owner, "XPSR");
                                    cx.notify();
                                },
                            )),
                        );
                        if selected.is_some_and(|s| s.name == "XPSR") {
                            stacked =
                                stacked.child(self.register_detail(report, role, "XPSR", p, cx));
                        }
                    } else {
                        stacked = stacked.child(register_row(name, value, p));
                    }
                }
            }
            body = body.child(stacked);
        }
        if !report.regs.is_empty() {
            let (mut live, open) = self.fault_card(role, "live", "Core registers at halt", p, cx);
            if open {
                for name in [
                    "r0",
                    "r1",
                    "r2",
                    "r3",
                    "r4",
                    "r5",
                    "r6",
                    "r7",
                    "r8",
                    "r9",
                    "r10",
                    "r11",
                    "r12",
                    "sp",
                    "lr",
                    "pc",
                    "xpsr",
                    "msp",
                    "psp",
                    "control",
                    "faultmask",
                    "basepri",
                    "primask",
                    "msplim",
                    "psplim",
                ] {
                    if let Some(value) = report.regs.get(name) {
                        live = live.child(register_row(name, value, p));
                    }
                }
            }
            body = body.child(live);
        }
        body.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use crate::{DebugWorkspace, PanelKind};
    use gpui::{
        AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext,
        Window,
    };
    use serde_json::json;
    use std::sync::Arc;

    struct FaultPane(Entity<DebugWorkspace>);
    impl Render for FaultPane {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let palette = va_gpui_kit::theme::current_palette(cx);
            gpui::div()
                .w(gpui::px(510.))
                .h(gpui::px(920.))
                .child(self.0.update(cx, |ws, cx| {
                    ws.inputs(window, cx);
                    let view = ws.presentations.views[&PanelKind::FaultAnalyzer].slots[0].1;
                    ws.fault_analyzer(view, &palette, cx)
                }))
        }
    }

    #[gpui::test]
    fn caught_usage_fault_keeps_both_source_links_when_decoding_cfsr(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let ws = cx.new(|_| DebugWorkspace::new());
        ws.update(cx, |ws,_| {
            ws.live.setup = Some(bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir()));
            ws.live.snapshot = crate::agent_activity::tests::snapshot();
            let role = "application".into();
            let context = bkpt_debug_runtime::HaltContext::capture(ws.live.snapshot.connection.as_ref().unwrap(), &role).unwrap();
            let source = |line| Some(bkpt_debug_model::SourceLocation {path:"main.c".into(),line});
            let report = serde_json::from_value(json!({
                "arch":{"core":"Cortex-M4","profile":"armv7-m","fpu":true},
                "caught":"vector-catch","exception":{"number":6,"name":"UsageFault"},"precision":"precise",
                "root_cause":"Invalid execution state","escalated":false,"fault_address":{"valid":false},
                "faults":[{"reg":"UFSR","bit":"INVSTATE","desc":"Invalid execution state"}],
                "raw":{"cfsr":"0x00020000"},"frame":{"trust":"good","pc":"0x0800010C","lr":"0x080002A7","xpsr":"0x200","r0":"0xA0"}
            })).unwrap();
            ws.live.snapshot.faults.entry(role).or_default().capture = Some(Arc::new(bkpt_debug_runtime::FaultCapture{
                context, source_revision:1,report,evidence:true,provenance:"halt-snapshot".into(),
                pc_source:source(111),lr_source:source(200),pc_function:Some("trig_invstate".into()),lr_function:Some("do_trigger".into())
            }));
            ws.layout.open(PanelKind::FaultAnalyzer.primary(),true);
        });
        let window = cx.add_window({
            let ws = ws.clone();
            move |_, _| FaultPane(ws)
        });
        let pos = cx
            .update_window(window.into(), |_, w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
                w.debug_element_bounds("fault-bit-application-INVSTATE")
                    .unwrap()
                    .center()
            })
            .unwrap();
        gpui::VisualTestContext::from_window(window.into(), cx)
            .simulate_click(pos, Default::default());
        cx.update_window(window.into(), |_, w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
            for selector in [
                "fault-open-source-application",
                "fault-open-lr-application",
                "fault-close-application",
            ] {
                assert!(
                    w.debug_element_bounds(selector).is_some(),
                    "{selector} must be rendered"
                );
            }
        })
        .unwrap();
        ws.read_with(cx, |ws, _| {
            assert_eq!(ws.fault_registers[&"application".into()].name, "CFSR")
        });
        let bounds = |selector: &str, cx: &mut TestAppContext| {
            cx.update_window(window.into(), |_, w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
                w.debug_element_bounds(selector)
            })
            .unwrap()
        };
        let click = |selector: &str, cx: &mut TestAppContext| {
            let point = bounds(selector, cx).expect("control is rendered").center();
            gpui::VisualTestContext::from_window(window.into(), cx)
                .simulate_click(point, Default::default());
        };
        assert!(bounds("fault-field-application-CFSR-INVSTATE", cx).is_some());
        click("fault-card-application-status", cx);
        assert!(bounds("fault-field-application-CFSR-INVSTATE", cx).is_none());
        assert!(bounds("fault-open-source-application", cx).is_some());
        click("fault-card-application-status", cx);
        assert!(bounds("fault-field-application-CFSR-INVSTATE", cx).is_some());
    }
}
