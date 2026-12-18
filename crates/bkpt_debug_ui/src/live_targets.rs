// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    DebugWorkspace,
    readiness::{self, Check},
    workspace::button,
};
use bkpt_debug_runtime::config::Setup;
use gpui::{prelude::*, *};
use gpui_component::tooltip::Tooltip;
use gpui_component::{Disableable, Sizable, button::{Button, ButtonVariants}, menu::{DropdownMenu, PopupMenuItem}};
use va_gpui_kit::theme::{Palette, sp};
use util::ResultExt;

fn recorded_firmware_label(path: &str, found: Option<bool>) -> String {
    match found {
        Some(true) => format!("Recorded · {path}"),
        Some(false) => format!("File not found: {path}"),
        None => format!("Recorded path (unchecked) · {path}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetSection {
    Toolkit,
    Probe,
    Simulators,
    Tools,
    Firmware,
    Discovery,
    Cores,
    Recorder,
}

impl TargetSection {
    pub const ALL: [Self; 6] = [
        Self::Probe,
        Self::Simulators,
        Self::Discovery,
        Self::Firmware,
        Self::Recorder,
        Self::Tools,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Toolkit => "Toolkit",
            Self::Probe => "Probe",
            Self::Simulators => "Simulators",
            Self::Tools => "Debug tools",
            Self::Firmware => "CPUs & firmware",
            Self::Discovery => "Device",
            Self::Cores => "CPU selection",
            Self::Recorder => "Recorder",
        }
    }

    pub fn visible(self) -> Self {
        match self {
            Self::Cores => Self::Firmware,
            Self::Toolkit => Self::Tools,
            section => section,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Toolkit => "toolkit",
            Self::Probe => "probe",
            Self::Tools => "tools",
            Self::Firmware => "firmware",
            Self::Discovery => "discovery",
            Self::Cores => "cores",
            Self::Recorder => "recorder",
            Self::Simulators => "simulators",
        }
    }
}

impl DebugWorkspace {
    fn edit_hardware_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.target_action("configure", cx) {
            self.live.snapshot.record_error(error);
            cx.notify();
            return;
        }
        self.inputs(window, cx);
        if let Some(form) = &self.live.form { form.update(cx, |form, cx| form.show_advanced(cx)); }
        cx.notify();
    }

    pub(crate) fn probe_selected_core_available(&self) -> bool {
        self.live.setup.as_ref().zip(self.live.snapshot.scan.as_ref())
            .is_some_and(|(setup, scan)| bkpt_debug_runtime::discovery::probe_selected_candidate(setup, scan).is_some())
    }

    pub(crate) fn map_target_core(&mut self, role: bkpt_debug_model::config::CoreRole, endpoint: String, cx: &mut Context<Self>) -> Result<(), String> {
        if self.recordings.active() || self.live.snapshot.connection.is_some() || self.live.snapshot.busy.is_some() || self.live.saving {
            return Err("Disconnect before changing a core access path.".into());
        }
        let scan = self.live.snapshot.scan.as_ref().ok_or("Connect & discover before mapping a core.")?;
        let setup = self.live.setup.as_ref().ok_or("Configure a session in Setup.")?;
        if setup.session.core(&role).is_none() { return Err("Unknown logical core.".into()); }
        if scan.probe.serial != setup.local.hardware.serial || scan.probe.kind != setup.local.hardware.probe_kind {
            return Err("The selected probe has changed. Connect & discover again.".into());
        }
        let candidate = if endpoint == "default" {
            bkpt_debug_runtime::discovery::probe_selected_candidate(setup, scan)
        } else { scan.attach_candidates.iter().find(|candidate| candidate.available && candidate.core_id == endpoint) }
            .ok_or("This core access path is not available in the current scan.")?;
        let resolved = candidate.core_id.as_str();
        if setup.local.cores.iter().any(|(other_role, binding)| other_role != &role
            && binding.endpoint.as_deref() == Some("default")
            && bkpt_debug_runtime::discovery::scan_core(scan, "default", binding.cpuid).is_none())
        {
            return Err("Choose a CPU for the unresolved automatic connection first.".into());
        }
        if setup.local.cores.iter().any(|(other_role, binding)| other_role != &role && binding.endpoint.as_deref()
            .and_then(|endpoint| bkpt_debug_runtime::discovery::scan_core(scan, endpoint, binding.cpuid)) == Some(resolved)) {
            return Err("Another logical core already uses this access path. Change that mapping first.".into());
        }
        let mut setup = setup.clone();
        let binding = setup.local.cores.entry(role).or_default();
        binding.endpoint = Some(endpoint);
        binding.cpuid = candidate.cpuid;
        self.live.setup = Some(setup.clone());
        self.live.form = None;
        self.live.saving = true;
        cx.emit(crate::DebugEvent::SaveSetup(Box::new(setup)));
        self.refresh_readiness(cx);
        cx.notify();
        Ok(())
    }

    pub(crate) fn targets(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(setup) = &self.live.setup else {
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .child(
                            button("targets-reload", "Reload configuration", p).on_click(
                                cx.listener(|_, _, _, cx| cx.emit(crate::DebugEvent::ReloadSetup)),
                            ),
                        ),
                )
                .child(crate::targets::render(&self.configuration, p))
                .into_any_element();
        };
        let snapshot = &self.live.snapshot;
        let idle = snapshot.connection.is_none() && snapshot.busy.is_none() && !self.live.saving;
        let mut header = div()
            .flex()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .gap(sp(4.))
            .p(sp(6.))
            .border_b_1()
            .border_color(p.border);
        if self.live.editing {
            let section = self.live.target_section.unwrap_or(TargetSection::Firmware).visible();
            header = header
                .child(div().flex_1().child(format!("Debug setup › {}", section.label())))
                .child(self.target_button("back", "Discard changes & return", p, cx))
                .child(
                    button(
                        "save-targets",
                        if self.live.saving {
                            "Saving…"
                        } else {
                            "Save"
                        },
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Err(reason) = this.save_target_configuration(cx) {
                            this.live.snapshot.record_error(reason);
                        }
                        cx.notify();
                    })),
                );
        } else {
            header = header.child(div().flex_1().child("Debug setup"));
            if snapshot.debug_probe_reserved && snapshot.phase == bkpt_debug_runtime::Phase::Failed {
                header = header.child(self.target_button("disconnect", "Release probe", p, cx));
            } else if snapshot.connection.is_some() {
                header = header.child(self.target_button("disconnect", "Disconnect", p, cx));
            }
            if snapshot.needs_refresh && snapshot.connection.is_some() {
                header = header.child(self.target_button("refresh", "Refresh status", p, cx));
            }
        }
        let mut shell = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(p.well)
            .text_size(sp(11.5))
            .child(header);
        if snapshot.busy.as_deref() == Some("Verifying built images and source files") {
            shell = shell.child(self.target_button("disconnect", "Cancel build verification", p, cx));
        }
        if let Some(error) = &snapshot.error {
            shell = shell.child(
                div()
                    .flex_shrink_0()
                    .p(sp(8.))
                    .text_color(p.err)
                    .child(error.clone()),
            );
        }
        if let Some(busy) = &snapshot.busy {
            shell = shell.child(
                div()
                    .flex_shrink_0()
                    .px(sp(8.))
                    .text_color(p.text_dim)
                    .child(busy.clone()),
            );
        }
        if self.live.editing {
            return shell
                .child(
                    div()
                        .id("live-targets-content")
                        .debug_selector(|| "live-targets-content".into())
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(sp(10.))
                        .children(self.live.form.clone()),
                )
                .into_any_element();
        }
        let next_setup = self.next_launch_setup();
        let checks = readiness::checks(
            next_setup.as_ref().unwrap_or(setup),
            snapshot,
            self.live.single_core.as_ref(),
            &self.live.file_readiness,
        );
        let section = self.live.target_section.unwrap_or_else(|| {
            readiness::first_missing(&checks)
                .and_then(|check| check.section)
                .unwrap_or(TargetSection::Firmware)
        }).visible();
        shell
            .child(self.readiness_list(&checks, section, p, cx))
            .child(div()
                .id(SharedString::from(format!("target-options-{}",section.id())))
                .debug_selector(|| "live-targets-content".into())
                .flex_1().min_w_0().min_h_0().overflow_y_scroll()
                .child(self.target_options(setup, &checks, section, idle, p, cx)))
            .into_any_element()
    }

    fn target_button(
        &self,
        action: &'static str,
        label: &'static str,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        button(SharedString::from(format!("targets-{action}")), label, p).on_click(cx.listener(
            move |this, _, _, cx| {
                if let Err(reason) = this.target_action(action, cx) {
                    this.live.snapshot.record_error(reason);
                    cx.notify();
                }
            },
        ))
    }

    fn target_options(
        &self,
        setup: &Setup,
        checks: &[Check],
        section: TargetSection,
        idle: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = div()
            .flex()
            .flex_col()
            .min_w_0()
            .p(sp(10.))
            .gap(sp(10.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(section.label()),
            );
        if let Some(check) = readiness::for_section(checks, section).filter(|_| section != TargetSection::Firmware) {
            body = body.child(
                div()
                    .text_color(if check.done || !check.required { p.text_dim } else { p.warn })
                    .child(check.detail.clone()),
            );
            if !check.done && !check.hint.is_empty() {
                body = body.child(div().text_color(p.text_dim).child(check.hint));
            }
        }
        if !idle
            && !matches!(
                section,
                TargetSection::Toolkit
                    | TargetSection::Tools
                    | TargetSection::Recorder
                    | TargetSection::Simulators
            )
        {
            body = body.child(div().text_color(p.text_dim).child(
                "Disconnect or wait for the current operation before changing target settings.",
            ));
        }
        match section {
            TargetSection::Toolkit | TargetSection::Tools => {
                if let Some(check) = readiness::for_section(checks, TargetSection::Toolkit).filter(|check| !check.done) {
                    body = body.child(div().text_color(p.warn).child(check.detail.clone()))
                        .child(div().text_color(p.text_dim).child(check.hint));
                }
                body = body
                    .child(button("targets-toolkit", "BKPT Tools", p).on_click(
                        cx.listener(|this, _, _, cx| this.open_tool_section(crate::workspace::ToolSection::Bkpt, cx)),
                    ))
                    .child(button("targets-debug-tools", "Debug & analysis", p).on_click(
                        cx.listener(|this, _, window, cx| this.open_app_settings(window, cx)),
                    ))
                    .child(
                        div()
                            .text_color(p.text_dim)
                            .child("Set each tool for this project or use its IDE default."),
                    );
                let mut paths: Vec<_> = if section == TargetSection::Toolkit {
                    self.live
                        .file_readiness
                        .engine
                        .as_ref()
                        .and_then(|result| result.as_ref().ok())
                        .map(|path| vec![("Toolkit", path)])
                        .unwrap_or_default()
                } else {
                    self.live
                        .file_readiness
                        .tools
                        .as_ref()
                        .and_then(|result| result.as_ref().ok())
                        .map(|tools| {
                            [
                                ("GDB", &tools.gdb),
                                ("Debug server", &tools.gdbserver),
                                ("Probe tool", &tools.probe),
                            ]
                            .into_iter()
                            .filter_map(|(label, path)| path.as_ref().map(|path| (label, path)))
                            .collect()
                        })
                        .unwrap_or_default()
                };
                if section == TargetSection::Tools {
                    if let Some(path) = self.live.file_readiness.engine.as_ref().and_then(|result| result.as_ref().ok()) {
                        paths.insert(0, ("Toolkit", path));
                    }
                }
                for (label, path) in paths {
                    let full_path = path.display().to_string();
                    body = body.child(
                        div().flex().flex_col().gap(sp(3.)).child(label).child(
                            div()
                                .id(SharedString::from(format!("target-tool-{label}")))
                                .text_color(p.text_dim)
                                .truncate()
                                .child(full_path.clone())
                                .tooltip(move |window, cx| {
                                    Tooltip::new(full_path.clone()).build(window, cx)
                                }),
                        ),
                    );
                }
            }
            TargetSection::Probe => body = body.child(self.target_probes(setup, idle, p, cx)),
            TargetSection::Simulators => body = body.child(button("debug-open-simulators", "Manage simulators in Tools", p)
                .on_click(cx.listener(|this, _, _, cx| this.open_simulators(cx)))) ,
            TargetSection::Discovery => body = body.child(self.target_scan(setup, idle, p, cx)),
            TargetSection::Cores | TargetSection::Firmware => {
                body = body.child(self.target_core_options(setup, section, idle, p, cx));
            }
            TargetSection::Recorder => {
                let enabled = setup.recorder_enabled();
                body = body.child(div().child("ViewAlyzer recorder"))
                    .child(button("recorder-switch", if enabled { "On" } else { "Off" }, p)
                        .when(enabled, |d| d.bg(p.accent_soft))
                        .on_click(cx.listener(move |this, _, _, cx| this.set_recorder_enabled(!enabled, cx))))
                    .child(div().text_color(p.text_dim).child(if enabled {
                        "Sessions drain the firmware's recorder ring (_VA_RAMBUF) into the trace view"
                    } else { "Sessions leave the firmware's recorder ring alone" }));
            }
        }
        body
    }

    fn target_probes(&self, setup: &Setup, idle: bool, p: &Palette, cx: &mut Context<Self>) -> Div {
        let snapshot = &self.live.snapshot;
        let mut body = div()
            .flex()
            .flex_col()
            .gap(sp(8.))
            .child(
                div()
                    .text_color(p.text_dim)
                    .child("Architecture & probe type"),
            )
            .child(self.architecture_choice("target-architecture", false, p, cx));
        if setup.uses_simulator() {
            return self.simulator_target(body, setup, idle, p, cx);
        }
        if idle {
            body = body.child(self.target_button("discover", "Refresh probes", p, cx))
                .child(button("advanced-probe-settings", "Advanced probe settings…", p)
                    .on_click(cx.listener(|this, _, window, cx| this.edit_hardware_settings(window, cx))));
        }
        if setup.uses_jlink() {
            let hardware = &setup.local.hardware;
            let (color, message) = match setup.jlink_probe_blocker() {
                Some(reason) => (p.warn, reason.to_owned()),
                None => (p.text_dim, format!("SEGGER device {} · SWD {} kHz · Change in Advanced probe settings",
                    hardware.device, hardware.speed_khz.unwrap_or(Setup::JLINK_DEFAULT_KHZ))),
            };
            body = body.child(div().text_color(color).child(message))
                .child(div().text_color(p.text_dim).child(format!(
                    "If {} is outside the standard installation, choose its folder in Tools > Debug & analysis > SEGGER J-Link installation.", Setup::JLINK_LIBRARY)));
        }
        body = body.child(div().text_color(p.text_dim).child("Detected probes"));
        if idle {
            for probe in snapshot
                .probes
                .iter()
                .filter(|probe| probe.kind == setup.local.hardware.probe_kind)
            {
                let probe = probe.clone();
                let selected = probe.serial == setup.local.hardware.serial
                    && probe.kind == setup.local.hardware.probe_kind;
                body = body.child(
                    button(
                        SharedString::from(format!("probe-{}-{}", probe.kind, probe.serial)),
                        format!(
                            "{}{} · {}",
                            if selected { "✓ " } else { "" },
                            probe.kind,
                            probe.serial
                        ),
                        p,
                    )
                    .when(selected, |d| d.bg(p.accent_soft))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Err(reason) = this.select_probe(&probe.kind, &probe.serial, cx) {
                            this.live.snapshot.record_error(reason);
                            cx.notify();
                        }
                    })),
                );
            }
        }
        if snapshot.probes_truncated {
            body = body.child(div().text_color(p.warn).child(
                "Probe discovery may be incomplete. Refresh after disconnecting unused probes.",
            ));
        }
        for unavailable in snapshot
            .probe_sources_unavailable
            .iter()
            .filter(|source| source.kind == setup.local.hardware.probe_kind)
        {
            body = body.child(div().text_color(p.warn).child(format!(
                "{} discovery unavailable: {}",
                unavailable.kind, unavailable.reason
            )));
        }

        if snapshot
            .probes
            .iter()
            .all(|probe| probe.kind != setup.local.hardware.probe_kind)
        {
            body = body.child(
                div()
                    .text_color(p.text_dim)
                    .child("No matching probes detected. Connect a probe and refresh the list."),
            );
        }
        body
    }

    pub(crate) fn scan_target_control(&self, id: &'static str, p: &Palette, cx: &mut Context<Self>) -> Div {
        if self.live.setup.as_ref().is_some_and(|setup| setup.target_scan_unavailable().is_some()) {
            return div();
        }
        let blocker = self.target_scan_blocker();
        let available = blocker.is_none();
        let hint = blocker.unwrap_or_else(|| "Detect the device and its CPUs without starting a debug session.".into());
        div().flex().flex_col().gap(sp(4.))
            .child(button(id, "Scan target", p).when(!available, |button| button.opacity(0.5))
                .when(available, |button| button.on_click(cx.listener(|this, _, _, cx| {
                    if let Err(error) = this.target_action("connect", cx) {
                        this.live.snapshot.record_error(error); cx.notify();
                    }
                }))))
            .child(div().text_color(p.text_dim).child(hint))
    }
    fn target_scan(&self, setup: &Setup, _idle: bool, p: &Palette, cx: &mut Context<Self>) -> Div {
        let snapshot = &self.live.snapshot;
        let mut body = div().flex().flex_col().gap(sp(8.));
        if let Some(reason) = setup.target_scan_unavailable() {
            body = body.child(div().text_color(p.text_dim).child(reason));
        } else {
            body = body.child(self.scan_target_control("targets-scan", p, cx));
        }
        if snapshot.scan.is_some() && !setup.uses_jlink() {
            body = body.child(self.core_choice("scan-session-cores", false, p, cx)).child(
                button("targets-show-cores", "Choose firmware for these CPUs…", p).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.live.target_section = Some(TargetSection::Cores);
                        cx.notify();
                    },
                )),
            );
        }
        if let Some(architecture) = &snapshot.architecture {
            body = body.child(
                div()
                    .text_color(p.text_dim)
                    .child(format!("Connected architecture: {architecture}")),
            );
        }
        if let Some(connection) = &snapshot.connection {
            for core in connection.cores().values() {
                let label = setup.session.core(&core.role).map(|configured| configured.label.as_str()).unwrap_or(&core.role.0);
                body = body.child(div().child(format!("{label} · {:?}", core.state)));
            }
        }
        if snapshot.scan.is_some() {
            body = body.child(self.target_discovery(p, cx));
        } else if setup.uses_jlink() && snapshot.connection.is_some() {
            body = body.child(div().text_color(p.text_dim).child(
                "No CoreSight inventory was returned for this session. After disconnecting, use Scan target to inspect the device."
            ));
        }
        let capability_report = snapshot
            .target_capabilities
            .as_ref()
            .or_else(|| snapshot.scan.as_ref().map(|scan| &scan.capabilities));
        if let Some(report) = capability_report {
            body = body.child(
                button(
                    "show-capabilities",
                    if self.live.show_capabilities {
                        "Hide Toolkit diagnostics"
                    } else {
                        "Toolkit diagnostics…"
                    },
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.live.show_capabilities = !this.live.show_capabilities;
                    cx.notify();
                })),
            );
            if self.live.show_capabilities {
                for (scope, features) in std::iter::once(("Target", &report.target)).chain(
                    report
                        .cores
                        .iter()
                        .map(|core| (core.core_id.as_str(), &core.features)),
                ) {
                    body = body.child(div().child(scope.to_owned()));
                    for (name, capability) in features {
                        body = body.child(div().pl(sp(8.)).text_color(p.text_dim).child(format!(
                            "{}: {:?} · {}",
                            name.replace('_', " "),
                            capability.state,
                            capability.reason
                        )));
                    }
                }
            }
        }

        if let Some(scan) = &snapshot.scan {
            for warning in &scan.warnings {
                body = body.child(div().text_color(p.warn).child(warning.clone()));
            }
        }
        body
    }

    fn build_firmware_choice(&self, setup: &Setup, idle: bool, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mut build = div().flex().flex_col().gap(sp(5.)).min_w_0();
        let Some(artifacts) = &self.live.next_launch else { return build };
        let images = artifacts.source().images();
        let names = images.iter().map(|image| {
            let name = image.source_path.file_name().unwrap_or_default().to_string_lossy();
            format!("{} · {name}", image.core_label)
        }).collect::<Vec<_>>().join(", ");
        let compatible = self.live.preview_launch.is_some();
        if compatible && artifacts.additional_images(setup).is_empty() { return build; }
        build = build.child(div().text_color(p.text_dim).child(format!("Latest build · {names}")));
        if !compatible {
            build = build.child(div().text_color(p.warn).child("Choose which CPU uses the saved connection."));
        } else if !idle {
            build = build.child(div().text_color(p.text_dim).child("For the next debug session"));
        }
        if idle && !self.live.editing {
            let choose_connection = artifacts.needs_draft_connection_choice(setup);
            let candidates: Vec<_> = images.iter()
                .filter(|built| choose_connection || setup.session.core(&built.target.core_role).is_none())
                .cloned().collect();
            let draft = setup.has_draft_firmware();
            for core in setup.session.cores.iter().filter(|core| choose_connection ||
                (!draft && core.images.len() == 1 && !images.iter().any(|built| built.target.core_role == core.role))) {
                if candidates.is_empty() { break; }
                let role = core.role.clone();
                let selected = self.live.build_core_reuse.get(&role);
                let label = selected.and_then(|target| candidates.iter().find(|built| &built.target == target)).map(|built| format!("Reuse for {} · {}", built.core_label, built.image_label)).unwrap_or_else(|| if choose_connection { "Choose build CPU…".into() } else { "Keep as separate firmware".into() });
                let candidates = candidates.clone();
                let weak = cx.weak_entity();
                build = build.child(div().flex().items_center().gap(sp(8.)).child(format!("Existing {}", core.label)).child(
                    Button::new(SharedString::from(format!("reuse-build-core-{}", role.0))).small().outline().label(label).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
                        let previous = role.clone(); let view = weak.clone();
                        menu = menu.item(PopupMenuItem::new(if choose_connection { "Choose build CPU…" } else { "Keep as separate firmware" }).on_click(move |_, _, cx| { view.update(cx, |this, cx| { this.live.build_core_reuse.remove(&previous); cx.notify(); }).log_err(); }));
                        for built in &candidates {
                            let target = built.target.clone(); let previous = role.clone(); let view = weak.clone();
                            menu = menu.item(PopupMenuItem::new(format!("Reuse for {} · {}", built.core_label, built.image_label)).on_click(move |_, _, cx| { view.update(cx, |this, cx| { this.live.build_core_reuse.insert(previous.clone(), target.clone()); cx.notify(); }).log_err(); }));
                        }
                        menu
                    })
                ));
            }
            build = build.child(div().flex().flex_wrap().gap(sp(6.))
                .child(Button::new("use-build-roles").small().primary().label(if choose_connection { "Use selected CPU" } else { "Add firmware" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Err(error) = this.adopt_build_roles(cx) { this.live.snapshot.record_error(error); cx.notify(); }
                    })))
                .child(Button::new("use-manual-images").small().outline().label("Keep current firmware")
                    .on_click(cx.listener(|this, _, _, cx| this.use_manual_images(cx)))));
        }
        build
    }

    fn target_core_options(
        &self,
        setup: &Setup,
        _section: TargetSection,
        idle: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = div().flex().flex_col().gap(sp(10.))
            .child(self.core_choice("setup-session-cores", false, p, cx));
        if self.live.firmware_undo.is_some() && idle {
            body = body.child(Button::new("undo-firmware").small().outline().label("Undo firmware change")
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Err(error) = this.undo_firmware_choice(cx) { this.live.snapshot.record_error(error); cx.notify(); }
                })));
        }
        if setup.session.cores.len() != 1 {
            body = body.child(self.build_firmware_choice(setup, idle, p, cx));
        }
        if idle && self.live.snapshot.scan.is_none() && setup.target_scan_unavailable().is_none() {
            body = body.child(self.scan_target_control("firmware-scan-device", p, cx));
        }
        let active = self.live.snapshot.connection.as_ref().and(self.live.snapshot.launch_setup.as_deref());
        let replay = self.recordings.active();
        let effective = if replay {
            setup.effective_config()
        } else {
            active.cloned().map(Ok).unwrap_or_else(|| self.next_launch_setup())
                .and_then(|launch| launch.effective_config()).or_else(|_| setup.effective_config())
        }.unwrap_or_else(|_| setup.session.clone());
        for core in effective.cores.iter().filter(|core| self.live.single_core.as_ref().is_none_or(|role| role == &core.role)) {
            let mut row = div().flex().flex_col().gap(sp(8.)).border_1().border_color(p.border).rounded(sp(4.)).p(sp(10.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(core.label.clone()));
            if setup.session.cores.len() == 1 { row = row.child(self.build_firmware_choice(setup, idle, p, cx)); }
            if let Some(source) = self.live.snapshot.locations.get(&core.role) {
                let source = source.clone();
                let role = core.role.clone();
                row = row.child(button(SharedString::from(format!("source-{}", core.role.0)),
                    format!("Stopped at {}:{}", source.path, source.line), p)
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate_source(role.clone(), source.clone(), 0, cx))));
            }
            for image in &core.images {
                let path = setup.path(&image.elf);
                let label = image.extra.get("label").and_then(serde_json::Value::as_str)
                    .unwrap_or(if core.images.len() == 1 { "Firmware" } else { &image.id.0 });
                let saved_elf = setup.local.cores.get(&core.role).and_then(|core| core.image_paths.get(&image.id))
                    .or_else(|| setup.session.core(&core.role).and_then(|core| core.images.iter().find(|saved| saved.id == image.id)).map(|saved| &saved.elf));
                let can_clear = saved_elf.is_some_and(|elf| !elf.starts_with("bkpt-build:"));
                let offer = match active {
                    Some(launch) => launch.launch_artifacts.as_ref(),
                    None => self.live.next_launch.as_ref(),
                };
                let selection = offer.map(|offer| offer.selected_image(&core.role, image)).transpose();
                let mismatch = selection.as_ref().err();
                let built = selection.as_ref().ok().copied().flatten().flatten();
                let display_path = if replay { path.as_path() } else { built.map(|built| built.source_path.as_path()).unwrap_or(&path) };
                let observed = self.live.file_readiness.found.get(&path).copied();
                let managed = bkpt_debug_runtime::launch::follows_build(image) || built.is_some();
                let found = active.is_some() || observed == Some(true);
                let warn = if replay { observed == Some(false) } else { !found || mismatch.is_some() };
                let full_path = bkpt_debug_runtime::launch::tool_path(display_path);
                let root = bkpt_debug_runtime::launch::tool_path(&setup.root);
                let ready_path = std::path::Path::new(&full_path).strip_prefix(&root)
                    .map(|path| path.display().to_string()).unwrap_or_else(|_| full_path.clone());
                let mut firmware = div().flex().flex_col().gap(sp(4.)).border_t_1().border_color(p.border).pt(sp(8.))
                    .child(div().child(format!("{label}{}", if core.images.len() > 1 && core.primary_image == image.id { " · default symbols" } else { "" })))
                    .child(div().id(SharedString::from(format!("firmware-path-{}-{}", core.role.0, image.id.0)))
                        .text_color(if warn { p.warn } else { p.text_dim }).truncate()
                        .child(if replay { recorded_firmware_label(&ready_path, observed) } else if let Some(error) = mismatch { error.clone() } else if managed && built.is_none() { "Build firmware to create this image".into() }
                            else if image.elf.starts_with("bkpt-build:") { "Choose an ELF file".into() }
                            else if !found && image.elf == "build/app.elf" { "Choose an ELF file".into() }
                            else if active.is_some() { format!("Running · {ready_path}") } else if found {
                                let source = if managed { "Build output" } else { "File" };
                                format!("{source} · {ready_path}")
                            } else { format!("File not found: {}", image.elf) })
                        .tooltip(move |window, cx| Tooltip::new(full_path.clone()).build(window, cx)));
                if idle {
                    let role = core.role.clone();
                    let image_id = image.id.clone();
                    let candidates = self.live.file_readiness.images.iter()
                        .map(|candidate| (candidate.clone(), candidate.strip_prefix(&setup.root)
                            .unwrap_or(candidate).display().to_string())).collect::<Vec<_>>();
                    let target = bkpt_debug_model::config::ImageTarget { core_role: role.clone(), image_id: image_id.clone() };
                    let mapped = self.live.available_build.as_ref().and_then(|offer| offer.follow_target(setup, &target));
                    let can_follow = mapped.is_some();
                    let target = mapped.cloned().unwrap_or(target);
                    let declared = setup.session.core(&role).is_some_and(|saved| saved.images.iter()
                        .any(|entry| entry.id == image_id && entry.elf.starts_with("bkpt-build:")));
                    if !managed && (can_follow || declared) {
                        let follow_id = format!("follow-build-{}-{}", role.0, image_id.0);
                        firmware = firmware.child(Button::new(SharedString::from(follow_id.clone()))
                            .debug_selector(move || follow_id.clone())
                            .small().outline().label("Use build output")
                            .disabled(!can_follow && self.build_view.is_none()).tooltip(if can_follow { "Use the build output mapped to this core and image" } else { "Build the selected configuration and follow its matching output" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.build_view.is_some() {
                                    if let Some(setup) = this.live.setup.clone() { cx.emit(crate::DebugEvent::BuildForImage(Box::new(setup), target.clone())); }
                                    return;
                                }
                                if let Err(error) = this.follow_build_image(target.clone(), cx) { this.show_debug_error(error, cx); }
                            })));
                    }
                    let weak = cx.weak_entity();
                    firmware = firmware.child(Button::new(SharedString::from(format!("found-firmware-{}-{}", role.0, image_id.0)))
                        .small().outline().label(if managed { "Override with file…" } else { "Choose ELF file…" }).dropdown_caret(true)
                        .dropdown_menu(move |mut menu, _, _| {
                            for (candidate, label) in &candidates {
                                let weak = weak.clone(); let role = role.clone(); let image = image_id.clone();
                                let candidate = candidate.clone();
                                let title = label.clone();
                                let selector = format!("alternate-{}-{}-{}", role.0, image.0, label.replace('\\', "/"));
                                menu = menu.item(PopupMenuItem::element(move |_, _| {
                                    let selector = selector.clone();
                                    div().debug_selector(move || selector.clone()).child(title.clone())
                                }).checked(!managed && candidate == path).on_click(move |_, _, cx| {
                                    weak.update(cx, |this, cx| {
                                        if let Err(error) = this.set_image_path(role.clone(), image.clone(), candidate.clone(), cx) {
                                            this.live.snapshot.record_error(error); cx.notify();
                                        }
                                    }).log_err();
                                }));
                            }
                            if can_clear {
                                let weak = weak.clone(); let role = role.clone(); let image = image_id.clone();
                                menu = menu.item(PopupMenuItem::new("Clear ELF selection").on_click(move |_, _, cx| {
                                    weak.update(cx, |this, cx| {
                                        if let Err(error) = this.clear_image_path(&role, &image, cx) { this.live.snapshot.record_error(error); cx.notify(); }
                                    }).log_err();
                                }));
                            }
                            let weak = weak.clone(); let role = role.clone(); let image = image_id.clone();
                            menu.item(PopupMenuItem::new("Browse…").on_click(move |_, _, cx| {
                                weak.update(cx, |this, cx| this.choose_elf(role.clone(), image.clone(), cx)).log_err();
                            }))
                        }));
                }
                row = row.child(firmware);
            }
            body = body.child(row.child(self.core_connection(setup, core, idle, p, cx)));
        }
        if !setup.uses_simulator() {
            body = body.child(button("manage-flash-commands", "Manage flash commands in Tools…", p)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_external_tools = true;
                    this.tool_section = crate::workspace::ToolSection::Flash;
                    cx.notify();
                })));
        }
        if idle { body = body.child(self.target_button("configure", "Edit firmware & peripherals…", p, cx)); }
        body
    }

    fn core_connection(&self, setup: &Setup, core: &bkpt_debug_model::config::CoreConfig, idle: bool, p: &Palette, cx: &mut Context<Self>) -> Div {
        let binding = setup.local.cores.get(&core.role);
        let endpoint = binding.and_then(|binding| binding.endpoint.as_deref());
        // A simulator serves the core itself; a probe scan left from hardware
        // describes another target.
        let simulated = setup.uses_simulator();
        let scan = self.live.snapshot.scan.as_ref().filter(|_| !simulated);
        let resolved = scan.and_then(|scan| endpoint.and_then(|endpoint| bkpt_debug_runtime::discovery::scan_core(scan, endpoint, binding.and_then(|binding| binding.cpuid))));
        let candidate = scan.and_then(|scan| scan.attach_candidates.iter().find(|candidate| Some(candidate.core_id.as_str()) == resolved));
        let mut row = div().flex().flex_col().gap(sp(6.));
        if simulated {
            let mcu = setup.simulator_mcu();
            return row.child(div().text_color(if mcu.is_some() { p.text_dim } else { p.warn }).child(match mcu {
                Some(mcu) => format!("Runs on the simulated {mcu} · no CPU selection needed"),
                None => "Runs on the simulator · choose the MCU model under Probe".into(),
            }));
        }
        if setup.uses_jlink() {
            let reason = setup.jlink_endpoint_blocker(self.live.single_core.as_ref());
            return row.child(div().text_color(if reason.is_some() { p.warn } else { p.text_dim })
                .child(reason.unwrap_or("J-Link uses the CPU selected by SEGGER during Attach or Start.")));
        }
        let description = candidate.map(|candidate| {
            if scan.is_some_and(|scan| scan.attach_candidates.len() > 1) { format!("Runs on {} · {}", candidate.name, candidate.core_id) }
            else { format!("Runs on {}", candidate.name) }
        })
            .unwrap_or_else(|| match (endpoint, scan) {
                (Some(_), None) => "CPU connection saved".into(),
                (None, None) if setup.local.hardware.architecture == "riscv" => "CPU detected at launch".into(),
                (None, None) => "Scan the device to identify its CPUs".into(),
                _ => "Choose the CPU for this firmware".into(),
            });
        row = row.child(div().text_color(if candidate.is_some() || (endpoint.is_some() && scan.is_none()) { p.text_dim } else { p.warn }).child(description));
        if let Some(candidate) = candidate.filter(|candidate| !candidate.available) {
            row = row.child(div().text_color(p.warn).child(candidate.reason.clone().unwrap_or_else(|| "The selected CPU is unavailable. Check the Device section.".into())));
        }
        if let Some(scan) = scan {
            if idle && (candidate.is_none() || scan.attach_candidates.len() > 1) {
                let automatic = self.probe_selected_core_available();
                let choices = scan.attach_candidates.iter().filter(|candidate| candidate.available)
                    .map(|candidate| (if automatic { "default".into() } else { candidate.core_id.clone() },
                        if scan.attach_candidates.len() == 1 { candidate.name.clone() } else { format!("{} · {}", candidate.name, candidate.core_id) }))
                    .collect::<Vec<(String, String)>>();
                if choices.is_empty() {
                    row = row.child(div().text_color(p.warn).child("No available CPU found. Check the Device section and scan again."));
                } else {
                    row = row.child(self.cpu_route_menu(core.role.clone(), "Choose CPU", choices, endpoint, cx));
                }
            }
        } else if idle && setup.local.hardware.architecture == "riscv" {
            row = row.child(div().text_color(p.text_dim).child("This target is identified when debugging starts. Multiple CPUs require explicit hart identifiers."))
                .child(button(SharedString::from(format!("cpu-hardware-{}", core.role.0)), "Set CPU identifiers…", p)
                    .on_click(cx.listener(|this, _, window, cx| this.edit_hardware_settings(window, cx))));
        }
        let role = core.role.clone();
        let advanced = self.live.advanced_core_connections.contains(&role);
        row = row.child(button(SharedString::from(format!("advanced-connection-{}", role.0)),
            if advanced { "Hide connection details" } else if endpoint.is_some_and(|endpoint| endpoint != "default") { "Advanced connection · custom override…" } else { "Advanced connection…" }, p)
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.live.advanced_core_connections.remove(&role) { this.live.advanced_core_connections.insert(role.clone()); }
                cx.notify();
            })));
        if advanced {
            row = row.child(div().text_color(p.text_dim).child(match endpoint {
                Some("default") => "Connection: Automatic (probe default)".into(),
                Some(endpoint) => format!("Connection override: {endpoint}"),
                None => "No connection selected".into(),
            }));
            if self.probe_selected_core_available() && endpoint.is_some_and(|endpoint| endpoint != "default") {
                row = row.child(div().text_color(p.warn).child("This explicit connection can limit trace features. Automatic uses the probe's default connection and trace setup."));
            }
            if let Some(scan) = scan.filter(|_| idle) {
                let mut choices = Vec::new();
                if self.probe_selected_core_available() { choices.push(("default".into(), "Automatic (recommended)".into())); }
                choices.extend(scan.attach_candidates.iter().filter(|candidate| candidate.available)
                    .map(|candidate| (candidate.core_id.clone(), format!("{} · {}", candidate.name, candidate.core_id))));
                if endpoint.is_some_and(|endpoint| endpoint != "default") && self.probe_selected_core_available() {
                    let role = core.role.clone();
                    row = row.child(Button::new(SharedString::from(format!("default-route-{}", role.0))).small().outline().label("Use probe default")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Err(error) = this.map_target_core(role.clone(), "default".into(), cx) { this.live.snapshot.record_error(error); cx.notify(); }
                        })));
                }
                row = row.child(self.cpu_route_menu(core.role.clone(), "Connection override", choices, endpoint, cx));
            }
        }
        row
    }

    fn cpu_route_menu(&self, role: bkpt_debug_model::config::CoreRole, label: &'static str, choices: Vec<(String, String)>, selected: Option<&str>, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = selected.map(str::to_owned);
        let weak = cx.weak_entity();
        Button::new(SharedString::from(format!("cpu-choice-{}-{label}", role.0))).small().outline().label(label).dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for (endpoint, label) in &choices {
                    let weak = weak.clone(); let role = role.clone(); let endpoint = endpoint.clone();
                    let selector = format!("cpu-route-{}-{endpoint}", role.0);
                    let title = label.clone();
                    menu = menu.item(PopupMenuItem::element(move |_, _| {
                        let selector = selector.clone();
                        div().debug_selector(move || selector.clone()).child(title.clone())
                    }).checked(selected.as_ref() == Some(&endpoint))
                        .on_click(move |_, _, cx| {
                            weak.update(cx, |this, cx| {
                                if let Err(error) = this.map_target_core(role.clone(), endpoint.clone(), cx) {
                                    this.live.snapshot.record_error(error); cx.notify();
                                }
                            }).log_err();
                        }));
                }
                menu
            })
    }
}

#[cfg(test)]
mod tests {
    use super::recorded_firmware_label;

    #[test]
    fn replay_distinguishes_an_unchecked_path_from_a_missing_file() {
        let path = "firmware/app.elf";
        assert_eq!(recorded_firmware_label(path, None), "Recorded path (unchecked) · firmware/app.elf");
        assert_eq!(recorded_firmware_label(path, Some(false)), "File not found: firmware/app.elf");
        assert_eq!(recorded_firmware_label(path, Some(true)), "Recorded · firmware/app.elf");
    }
}
