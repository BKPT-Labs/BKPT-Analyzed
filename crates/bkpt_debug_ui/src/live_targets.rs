// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{
    DebugWorkspace,
    readiness::{self, Check},
    target_actions::FirmwareSlot,
    workspace::button,
};
use bkpt_debug_runtime::{Snapshot, config::Setup, discovery::{self, CpuAnswer, TargetCpu}};
use gpui::{prelude::*, *};
use gpui_component::tooltip::Tooltip;
use gpui_component::{Disableable, Sizable, button::{Button, ButtonVariants}, menu::{DropdownMenu, PopupMenu, PopupMenuItem}};
use va_gpui_kit::theme::{Palette, sp};
use util::ResultExt;

fn recorded_firmware_label(path: &str, found: Option<bool>) -> String {
    match found {
        Some(true) => format!("Recorded · {path}"),
        Some(false) => format!("File not found: {path}"),
        None => format!("Recorded path (unchecked) · {path}"),
    }
}

pub(crate) const NOT_REACHED: &str = "The last scan did not reach this CPU. It can be off until the firmware of another CPU starts it.";

/// The workspace ELFs as menu rows, and the file dialog below them.
fn elf_rows(mut menu: PopupMenu, slot: &FirmwareSlot, files: &[(std::path::PathBuf, String)], chosen: Option<&std::path::Path>, view: &WeakEntity<DebugWorkspace>) -> PopupMenu {
    for (path, label) in files {
        let (view, slot, path) = (view.clone(), slot.clone(), path.clone());
        let title = label.clone();
        let selector = format!("alternate-{}-{}", slot.id(), label.replace('\\', "/"));
        menu = menu.item(PopupMenuItem::element(move |_, _| {
            let selector = selector.clone();
            div().debug_selector(move || selector.clone()).child(title.clone())
        }).checked(chosen == Some(path.as_path())).on_click(move |_, _, cx| {
            view.update(cx, |this, cx| {
                if let Err(error) = this.place_firmware(slot.clone(), path.clone(), cx) {
                    this.live.snapshot.record_error(error); cx.notify();
                }
            }).log_err();
        }));
    }
    menu
}

fn browse_row(menu: PopupMenu, slot: FirmwareSlot, view: WeakEntity<DebugWorkspace>) -> PopupMenu {
    menu.item(PopupMenuItem::new("Browse…").on_click(move |_, _, cx| {
        view.update(cx, |this, cx| this.choose_elf(slot.clone(), cx)).log_err();
    }))
}

/// The CPUs that need a row of their own, next to the cores that the project has. A core
/// that still waits for its CPU can be any of them, and then its own card asks for it.
fn cpus_to_offer(setup: &Setup, snapshot: &Snapshot) -> Vec<TargetCpu> {
    let Some(scan) = &snapshot.scan else { return Vec::new() };
    let free = discovery::unassigned_cpus(setup, scan);
    let untouched = crate::setup_form::untouched_core(setup);
    let waiting = setup.session.cores.iter().filter(|core| Some(&core.role) != untouched
        && setup.local.cores.get(&core.role).and_then(|binding| discovery::bound_cpu(scan, binding)).is_none()).count();
    if waiting < free.len() { free } else { Vec::new() }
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
        let cpu = discovery::target_cpus(scan).into_iter().find(|cpu| cpu.core_id == endpoint)
            .ok_or_else(|| format!("The current scan does not name {endpoint}."))?;
        if let CpuAnswer::Unavailable(reason) = &cpu.answer {
            return Err(format!("{} is not available: {reason}", cpu.title()));
        }
        let user = setup.session.cores.iter().find(|core| core.role != role && setup.local.cores.get(&core.role)
            .and_then(|binding| discovery::bound_cpu(scan, binding)).is_some_and(|used| used.core_id == cpu.core_id));
        if let Some(user) = user {
            return Err(format!("{} already runs on {}. Choose another CPU for it first.", user.label, cpu.title()));
        }
        let mut setup = setup.clone();
        let binding = setup.local.cores.entry(role).or_default();
        // An earlier scan can have read the CPUID of a CPU that is off now.
        if binding.endpoint.as_ref() != Some(&endpoint) || cpu.cpuid.is_some() { binding.cpuid = cpu.cpuid; }
        binding.endpoint = Some(endpoint);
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
            header = header.child(div().text_color(p.text_dim).child("Connection"))
                .child(self.architecture_choice("target-architecture", false, p, cx));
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
        let section = match section {
            TargetSection::Tools | TargetSection::Toolkit => TargetSection::Firmware,
            TargetSection::Simulators => TargetSection::Probe,
            TargetSection::Discovery if setup.uses_simulator() => TargetSection::Probe,
            other => other,
        };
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
            .gap(sp(10.));
        if let Some(check) = readiness::for_section(checks, section)
            .filter(|check| section != TargetSection::Firmware && !readiness::first_missing(checks).is_some_and(|first| std::ptr::eq(first, *check)))
        {
            body = body.child(div().text_color(if check.done || !check.required {p.text_dim} else {p.warn}).child(check.detail.clone()));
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
            TargetSection::Probe | TargetSection::Simulators => body = body.child(self.target_probes(setup, idle, p, cx)),
            TargetSection::Discovery => body = body.child(self.target_scan(setup, idle, p, cx)),
            TargetSection::Cores | TargetSection::Firmware | TargetSection::Toolkit | TargetSection::Tools => {
                body = body.child(self.target_core_options(setup, section, idle, p, cx));
            }
            TargetSection::Recorder => {
                let recording = self.session_recording(cx);
                body = body.child(crate::workspace::checkbox("setup-record-session", "Record debug sessions", recording.on, p)
                    .disabled(recording.locked)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_session_recording(window, cx))))
                    .child(div().text_color(p.text_dim).child("Replay stops, commands and inspections in Evidence."))
                    .when_some(recording.error, |body, error| body.child(div().text_color(p.err).child(error)));
                if recording.configurable {
                    body = body.child(button("setup-recording-options", "Recording options…", p)
                        .on_click(cx.listener(|this, _, window, cx| this.open_recording_settings(window, cx))));
                }
                let enabled = setup.recorder_enabled();
                body = body.child(crate::workspace::checkbox("recorder-switch", "Capture ViewAlyzer firmware events", enabled, p)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_recorder_enabled(!enabled, cx))))
                    .child(div().text_color(p.text_dim).child("Read the firmware recorder ring during debugging."));
            }
        }
        body
    }

    fn target_probes(&self, setup: &Setup, idle: bool, p: &Palette, cx: &mut Context<Self>) -> Div {
        let snapshot = &self.live.snapshot;
        let mut body = div()
            .flex()
            .flex_col()
            .gap(sp(8.));
        if setup.uses_simulator() {
            return self.simulator_target(body, setup, idle, p, cx);
        }
        if idle {
            body = body.child(self.target_button("discover", "Refresh probes", p, cx))
                .child(button("advanced-probe-settings", "Advanced probe settings…", p)
                    .on_click(cx.listener(|this, _, window, cx| this.edit_hardware_settings(window, cx))));
        }
        body = body.child(div().text_color(p.text_dim).child("Detected probes"));
        if idle {
            for probe in snapshot
                .probes
                .iter()
                .filter(|probe| probe.kind == setup.local.hardware.probe_kind)
            {
                let probe = probe.clone();
                let problem = probe.problem.clone();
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
                body = body.children(problem.map(|problem| div().pl(sp(8.)).text_color(p.warn).child(problem)));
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
            .child(button(id, "Scan target", p).debug_selector(move || id.into()).when(!available, |button| button.opacity(0.5))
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
        if snapshot.scan.is_some() {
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
        let scan = self.live.snapshot.scan.as_ref().filter(|_| idle && !self.recordings.active() && !setup.uses_simulator());
        let offered = scan.map(|_| cpus_to_offer(setup, &self.live.snapshot)).unwrap_or_default();
        // Once the CPUs are known, each has its own row. The first CPU of a new project is then
        // one of them, and would only be a second place for the same choice.
        let hidden = crate::setup_form::untouched_core(setup).filter(|_| !offered.is_empty() && self.live.next_launch.is_none());
        let all_answered = scan.map(discovery::target_cpus)
            .is_some_and(|cpus| !cpus.is_empty() && cpus.iter().all(|cpu| cpu.answer == CpuAnswer::Ready));
        if idle && !self.recordings.active() && !setup.uses_simulator() && !all_answered {
            body = body.child(self.scan_target_control("firmware-scan", p, cx));
        }
        if setup.session.cores.len() != 1 {
            body = body.child(self.build_firmware_choice(setup, idle, p, cx));
        }
        let active = self.live.snapshot.connection.as_ref().and(self.live.snapshot.launch_setup.as_deref());
        let replay = self.recordings.active();
        let effective = if replay {
            setup.effective_config()
        } else {
            active.cloned().map(Ok).unwrap_or_else(|| self.next_launch_setup())
                .and_then(|launch| launch.effective_config()).or_else(|_| setup.effective_config())
        }.unwrap_or_else(|_| setup.session.clone());
        let in_session = |role| self.live.single_core.as_ref().is_none_or(|selected| selected == role);
        for core in effective.cores.iter().filter(|core| if idle && !replay { hidden != Some(&core.role) } else { in_session(&core.role) }) {
            let mut heading = div().flex().items_center().justify_between()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(core.label.clone()));
            if idle && !replay && setup.session.cores.len() > 1 && setup.session.core(&core.role).is_some_and(|core| !crate::setup_form::build_owns(core)) {
                let role = core.role.clone();
                heading = heading.child(Button::new(SharedString::from(format!("remove-cpu-{}", role.0))).ghost().xsmall().label("Remove").tooltip(format!("Remove {} and its firmware from this project", core.label))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Err(error) = this.remove_cpu(&role, cx) { this.live.snapshot.record_error(error); cx.notify(); }
                    })));
            }
            let mut row = div().flex().flex_col().gap(sp(8.)).border_1().border_color(p.border).rounded(sp(4.)).p(sp(10.))
                .debug_selector({ let role = core.role.0.clone(); move || format!("cpu-card-{role}") }).child(heading)
                .when(!in_session(&core.role), |row| row.child(div().text_color(p.text_dim).child("Not in the next debug session")));
            if setup.session.cores.len() == 1 { row = row.child(self.build_firmware_choice(setup, idle, p, cx)); }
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
                let nothing_chosen = if managed { built.is_none() } else {
                    image.elf.starts_with("bkpt-build:") || (!found && image.elf == "build/app.elf")
                };
                // The dropdown below names the file. This line is for what the name does not say.
                let named_below = idle && !nothing_chosen && !managed && found && mismatch.is_none();
                let button_path = full_path.clone();
                let chosen_file = ready_path.clone();
                let mut firmware = div().flex().flex_col().gap(sp(4.)).border_t_1().border_color(p.border).pt(sp(8.))
                    .child(div().child(format!("{label}{}", if core.images.len() > 1 && core.primary_image == image.id { " · default symbols" } else { "" })))
                    .when(!named_below, |firmware| firmware.child(div().id(SharedString::from(format!("firmware-path-{}-{}", core.role.0, image.id.0)))
                        .text_color(if warn { p.warn } else { p.text_dim }).truncate()
                        .child(if replay { recorded_firmware_label(&ready_path, observed) } else if let Some(error) = mismatch { error.clone() } else if managed && built.is_none() { "Build firmware to create this image".into() }
                            else if image.elf.starts_with("bkpt-build:") { "Choose an ELF file".into() }
                            else if !found && image.elf == "build/app.elf" { "Choose an ELF file".into() }
                            else if active.is_some() { format!("In this session · {ready_path}") } else if found {
                                let source = if managed { "Build output" } else { "File" };
                                format!("{source} · {ready_path}")
                            } else { format!("File not found: {}", image.elf) })
                        .tooltip(move |window, cx| Tooltip::new(full_path.clone()).build(window, cx))));
                if idle {
                    let role = core.role.clone();
                    let image_id = image.id.clone();
                    let candidates = self.project_elfs(setup);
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
                    let slot = FirmwareSlot::Image(role.clone(), image_id.clone());
                    firmware = firmware.child(Button::new(SharedString::from(format!("found-firmware-{}", slot.id())))
                        .small().outline().label(if nothing_chosen { "Choose ELF file…".into() } else if managed { format!("Build output · {chosen_file}") } else { chosen_file })
                        .max_w_full().tooltip(button_path).dropdown_caret(true)
                        .dropdown_menu(move |mut menu, _, _| {
                            menu = elf_rows(menu, &slot, &candidates, Some(path.as_path()).filter(|_| !managed), &weak);
                            if can_clear {
                                let weak = weak.clone(); let role = role.clone(); let image = image_id.clone();
                                menu = menu.item(PopupMenuItem::new("Clear ELF selection").on_click(move |_, _, cx| {
                                    weak.update(cx, |this, cx| {
                                        if let Err(error) = this.clear_image_path(&role, &image, cx) { this.live.snapshot.record_error(error); cx.notify(); }
                                    }).log_err();
                                }));
                            }
                            browse_row(menu, slot.clone(), weak.clone())
                        }));
                }
                row = row.child(firmware);
            }
            body = body.child(row.child(self.core_connection(setup, core, idle, p, cx)));
        }
        for cpu in &offered {
            let core_id = cpu.core_id.clone();
            body = body.child(div().flex().flex_col().gap(sp(8.)).border_1().border_color(p.border).rounded(sp(4.)).p(sp(10.))
                .debug_selector(move || format!("free-cpu-{core_id}"))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(cpu.title()))
                .child(div().text_color(p.warn).child("No firmware chosen for this CPU"))
                .child(self.add_firmware_menu(setup, FirmwareSlot::Cpu(Some(cpu.core_id.clone())), "Choose ELF file…", cx))
                .children(match &cpu.answer {
                    CpuAnswer::Ready => None,
                    CpuAnswer::NotReached => Some(NOT_REACHED.to_owned()),
                    CpuAnswer::Unavailable(reason) => Some(format!("Not available: {reason}")),
                }.map(|text| div().text_color(p.text_dim).child(text))));
        }
        if idle && !replay {
            body = body.child(self.add_firmware_menu(setup, FirmwareSlot::Cpu(None), "Add another CPU…", cx))
                .child(self.target_button("configure", "Edit firmware & peripherals…", p, cx));
        }
        body
    }

    fn project_elfs(&self, setup: &Setup) -> Vec<(std::path::PathBuf, String)> {
        self.live.file_readiness.images.iter().map(|path| (path.clone(),
            path.strip_prefix(&setup.root).unwrap_or(path).display().to_string())).collect()
    }

    fn add_firmware_menu(&self, setup: &Setup, slot: FirmwareSlot, label: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let files = self.project_elfs(setup);
        let weak = cx.weak_entity();
        div().flex().child(Button::new(SharedString::from(format!("choose-firmware-{}", slot.id())))
            .small().outline().label(label).tooltip("Choose the ELF file that this CPU runs").dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| browse_row(elf_rows(menu, &slot, &files, None, &weak), slot.clone(), weak.clone())))
    }

    fn core_connection(&self, setup: &Setup, core: &bkpt_debug_model::config::CoreConfig, idle: bool, p: &Palette, cx: &mut Context<Self>) -> Div {
        let binding = setup.local.cores.get(&core.role);
        let endpoint = binding.and_then(|binding| binding.endpoint.as_deref());
        // A simulator serves the core itself; a probe scan left from hardware
        // describes another target.
        let simulated = setup.uses_simulator();
        let scan = self.live.snapshot.scan.as_ref().filter(|_| !simulated);
        let cpus = scan.map(discovery::target_cpus).unwrap_or_default();
        let cpu = scan.and_then(|scan| binding.and_then(|binding| discovery::bound_cpu(scan, binding)));
        let mut row = div().flex().flex_col().gap(sp(6.));
        if simulated {
            let mcu = setup.simulator_mcu();
            return row.child(div().text_color(if mcu.is_some() { p.text_dim } else { p.warn }).child(match mcu {
                Some(mcu) => format!("Runs on the simulated {mcu} · no CPU selection needed"),
                None => "Runs on the simulator · choose the MCU model under Simulator".into(),
            }));
        }
        let name = |cpu: &TargetCpu| if cpus.len() > 1 { cpu.title() } else { cpu.name.clone() };
        let description = cpu.as_ref().map(|cpu| format!("Runs on {}", name(cpu)))
            .unwrap_or_else(|| match (endpoint, scan) {
                (Some(_), None) => "CPU connection saved".into(),
                (None, None) => "Scan the device to identify its CPUs".into(),
                _ => "Choose the CPU for this firmware".into(),
            });
        let named_below = idle && cpu.is_some() && cpus.len() > 1;
        if !named_below {
            row = row.child(div().text_color(if cpu.is_some() || (endpoint.is_some() && scan.is_none()) { p.text_dim } else { p.warn }).child(description));
        }
        match cpu.as_ref().map(|cpu| &cpu.answer) {
            Some(CpuAnswer::Unavailable(reason)) => row = row.child(div().text_color(p.warn).child(format!("Not available: {reason}"))),
            Some(CpuAnswer::NotReached) => {
                let unread = binding.is_none_or(|binding| binding.cpuid.is_none());
                row = row.child(div().text_color(p.warn).child(NOT_REACHED))
                    .when(unread, |row| row.child(div().text_color(p.text_dim).child("To debug it, scan once while it runs.")));
            }
            Some(CpuAnswer::Ready) | None => {}
        }
        if scan.is_some() && idle && (cpu.is_none() || cpus.len() > 1) {
            let choices = cpus.iter().filter(|cpu| !matches!(cpu.answer, CpuAnswer::Unavailable(_)))
                .map(|cpu| (cpu.core_id.clone(), name(cpu))).collect::<Vec<(String, String)>>();
            if choices.is_empty() {
                row = row.child(div().text_color(p.warn).child("No available CPU found. Check the Device section and scan again."));
            } else {
                row = row.child(self.cpu_route_menu(core.role.clone(), choices, endpoint, cpu.as_ref().map(name), cx));
            }
        }
        let role = core.role.clone();
        let advanced = self.live.advanced_core_connections.contains(&role);
        row = row.child(button(SharedString::from(format!("advanced-connection-{}", role.0)),
            if advanced { "Hide connection details" } else { "Connection details…" }, p)
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.live.advanced_core_connections.remove(&role) { this.live.advanced_core_connections.insert(role.clone()); }
                cx.notify();
            })));
        if advanced {
            row = row.child(div().text_color(p.text_dim).child(match endpoint {
                Some("default") => "Connection: the only CPU that Toolkit finds".into(),
                Some(endpoint) => format!("Connection: {endpoint}"),
                None => "No connection selected".into(),
            }));
        }
        row
    }

    fn cpu_route_menu(&self, role: bkpt_debug_model::config::CoreRole, choices: Vec<(String, String)>, selected: Option<&str>, chosen: Option<String>, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = selected.map(str::to_owned);
        let weak = cx.weak_entity();
        Button::new(SharedString::from(format!("cpu-choice-{}", role.0))).small().outline()
            .label(chosen.unwrap_or_else(|| "Choose CPU…".into())).tooltip("Choose the CPU that runs this firmware").max_w_full().dropdown_caret(true)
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
    use crate::{DebugEvent, DebugWorkspace, FirmwareChoice, live_targets::TargetSection, readiness};
    use bkpt_debug_runtime::{SessionMode, config::Setup};
    use bkpt_toolkit_client::configuration::{load_workspace, save_setup_if_current};
    use gpui::{AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window, div, px, size};
    use serde_json::{Value, json};

    struct SetupPage(Entity<DebugWorkspace>);
    impl Render for SetupPage {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let p = va_gpui_kit::theme::current_palette(cx);
            div().flex().flex_col().size_full().child(self.0.update(cx, |workspace, cx| workspace.targets(&p, cx)))
        }
    }

    /// A project folder with ELF files and no `.bkpt`, its Setup page in a window, and the
    /// host's own save and load.
    struct Page {
        project: tempfile::TempDir,
        workspace: Entity<DebugWorkspace>,
        visual: VisualTestContext,
        disk_full: std::rc::Rc<std::cell::Cell<bool>>,
    }

    impl Page {
        fn open(project: tempfile::TempDir, cx: &mut TestAppContext) -> Self {
            let workspace = cx.new(|_| DebugWorkspace::new());
            let setup = load_workspace(project.path(), None).unwrap();
            let disk_full = std::rc::Rc::new(std::cell::Cell::new(false));
            let fails = disk_full.clone();
            workspace.update(cx, |workspace, cx| {
                workspace.live.single_core = match setup.session.cores.as_slice() { [only] => Some(only.role.clone()), _ => None };
                workspace.live.snapshot.scan = setup.restored_discovery();
                workspace.live.saved_setup = Some(setup.clone());
                workspace.live.setup = Some(setup);
                workspace.live.target_section = Some(TargetSection::Firmware);
                workspace.refresh_readiness(cx);
                cx.subscribe(&cx.entity(), move |workspace, _, event, cx| {
                    if let DebugEvent::SaveSetup(setup) = event {
                        let previous = workspace.setup_save_base().cloned();
                        let result = if fails.get() { Err("The disk is full".into()) } else { save_setup_if_current(*setup.clone(), previous.as_ref()) };
                        workspace.saved(result, cx);
                        // No runtime worker runs here, so the refresh after a save has no one to send to.
                        workspace.live.snapshot.busy = None;
                        if workspace.live.snapshot.error.as_deref() == Some("Debug workspace is not ready") {
                            workspace.live.snapshot.error = None;
                        }
                    }
                }).detach();
            });
            let content = cx.new(|cx| {
                cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
                SetupPage(workspace.clone())
            });
            let window = cx.add_window(move |window, cx| gpui_component::Root::new(content, window, cx));
            let mut visual = VisualTestContext::from_window(window.into(), cx);
            visual.simulate_resize(size(px(900.), px(2400.)));
            visual.run_until_parked();
            Self { project, workspace, visual, disk_full }
        }

        fn new(elfs: &[&str], cx: &mut TestAppContext) -> Self {
            cx.update(gpui_component::init);
            let project = tempfile::tempdir().unwrap();
            for elf in elfs {
                let path = project.path().join(elf);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, b"\x7fELF fixture").unwrap();
            }
            Self::open(project, cx)
        }

        fn shows(&mut self, selector: &str) -> bool {
            self.visual.run_until_parked();
            self.visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                window.debug_element_bounds(selector).is_some()
            })
        }

        fn click(&mut self, selector: &str) {
            assert!(self.shows(selector), "{selector} is not on the page");
            let bounds = self.visual.update(|window, _| window.debug_element_bounds(selector).unwrap());
            self.visual.simulate_click(bounds.center(), Default::default());
            self.visual.run_until_parked();
            self.workspace.read_with(&self.visual, |workspace, _| assert_eq!(workspace.live.snapshot.error, None, "after {selector}"));
        }

        fn choose(&mut self, menu: &str, row: &str) {
            self.click(menu);
            self.click(row);
        }

        /// What the runtime worker does with the answer of a scan.
        fn scanned(&mut self, scan: Value) {
            let scan = serde_json::from_value(scan).unwrap();
            self.workspace.update(&mut self.visual, |workspace, cx| {
                let mut proposed = bkpt_debug_runtime::configure_discovered(workspace.live.setup.as_ref().unwrap(), &scan).unwrap();
                proposed.remember_discovery(&scan).unwrap();
                workspace.live.snapshot.scan = Some(scan);
                workspace.live.snapshot.discovered_setup = Some(proposed.clone());
                assert!(workspace.adopt_discovered_setup(&proposed, cx).unwrap());
                cx.notify();
            });
            self.visual.run_until_parked();
        }

        fn agent_chooses(&mut self, core_id: &str, elf: &str, role: Option<&str>) -> Result<(), String> {
            let choice = self.choice(core_id, elf, role);
            let result = self.workspace.update(&mut self.visual, |workspace, cx| workspace.agent_choose_firmware(&choice, cx));
            self.visual.run_until_parked();
            result
        }

        fn choice(&self, core_id: &str, elf: &str, role: Option<&str>) -> FirmwareChoice {
            FirmwareChoice { core_id: core_id.into(), elf: self.project.path().join(elf), image: None, role: role.map(Into::into) }
        }

        fn setup(&self) -> Setup {
            self.workspace.read_with(&self.visual, |workspace, _| workspace.live.setup.clone().unwrap())
        }

        fn saved(&self) -> Setup {
            load_workspace(self.project.path(), None).unwrap()
        }

        fn row(&self, section: TargetSection) -> (bool, String) {
            self.workspace.read_with(&self.visual, |workspace, _| {
                let checks = readiness::checks(workspace.live.setup.as_ref().unwrap(), &workspace.live.snapshot,
                    workspace.live.single_core.as_ref(), &workspace.live.file_readiness);
                let check = checks.iter().find(|check| check.section == Some(section)).unwrap();
                (check.done, check.detail.clone())
            })
        }

        /// The place, label and ELF of every core that a session would open.
        fn session(&self) -> Vec<(String, String)> {
            let setup = self.saved();
            let config = setup.open_config(SessionMode::Start).unwrap();
            let mut cores: Vec<_> = config.cores.iter().map(|core| {
                let elf = core.images[0].elf.strip_prefix(&setup.root).unwrap();
                (core.id.clone(), elf.to_string_lossy().replace('\\', "/"))
            }).collect();
            cores.sort();
            cores
        }
    }

    fn select_probe(page: &mut Page) {
        page.workspace.update(&mut page.visual, |workspace, cx| {
            workspace.live.snapshot.probes = vec![serde_json::from_value(json!({"kind": "stlink", "serial": "fixture", "version": "", "problem": null})).unwrap()];
            workspace.select_probe("stlink", "fixture", cx).unwrap();
        });
        page.visual.run_until_parked();
    }

    /// `known` is what the chip catalog of Toolkit says, as access port and name.
    fn scan(complete: bool, found: &[(&str, &str, Option<u32>)], known: &[(u32, &str)]) -> Value {
        let cores: Vec<_> = known.iter().map(|(ap, label)| json!({
            "id": format!("core{ap}"), "label": label, "ap": ap, "scsBase": "0xE000E000",
            "discovered": found.iter().position(|(id, ..)| *id == format!("ap{ap}:0xe000e000")).map_or(-1, |at| at as i32),
        })).collect();
        json!({
            "probe": {"kind": "stlink", "serial": "fixture", "version": "test"},
            "effects": {"target_writes": true, "halt": false, "reset": false},
            "topology": {"schema": 1, "apStart": 0, "apLimit": 1, "completeWithinBounds": complete, "issues": if complete { 0 } else { 65 },
                "accessPorts": [{"ap": 0, "state": "absent", "idr": "0x00000000", "base": "0x00000000", "issues": 0}],
                "tables": [], "components": [], "cores": []},
            "attach_candidates": found.iter().map(|(id, name, cpuid)| json!({"core_id": id, "name": name, "cpuid": cpuid, "available": true, "reason": null})).collect::<Vec<_>>(),
            "capabilities": {"target": {}, "cores": []},
            "hardware": {"schema": 1, "cores": [], "components": []},
            "debug_profile": if known.is_empty() { Value::Null } else { json!({"id": "chip", "label": "Chip", "confirmed": false, "cores": cores,
                "reset": {"available": true, "scope": "target", "reason": ""},
                "swo": {"available": true, "mode": "single-source", "clockCore": 0, "reason": ""}}) },
            "debug_profile_status": if known.is_empty() { "unmatched" } else { "matched" }, "configuration": null, "warnings": []
        })
    }

    const M7: (&str, &str, Option<u32>) = ("ap0:0xe000e000", "Cortex-M7", Some(0x411f_c271));
    const M4: (&str, &str, Option<u32>) = ("ap3:0xe000e000", "Cortex-M4", Some(0x410f_c241));
    const M7_ELF: &str = "build/win/CM7/freertos.elf";
    const M4_ELF: &str = "build/win/CM4/zephyr/zephyr.elf";

    // The scan is the one of a NUCLEO-H755ZI-Q whose M7 had not started the M4 (2026-12-31).
    #[gpui::test]
    fn both_cpus_of_a_new_project_get_their_elf_although_one_is_off(cx: &mut TestAppContext) {
        let mut page = Page::new(&[M7_ELF, M4_ELF], cx);
        select_probe(&mut page);
        assert!(page.shows("cpu-card-application") && page.shows("choose-firmware-cpu-new") && page.shows("firmware-scan"));

        let chip = [(0, "Cortex-M7"), (3, "Cortex-M4")];
        page.scanned(scan(false, &[M7], &chip));
        assert!(page.shows("free-cpu-ap0:0xe000e000") && page.shows("free-cpu-ap3:0xe000e000"));
        assert!(!page.shows("cpu-card-application"), "the CPUs are known, so nothing asks a second time");
        assert_eq!(page.setup().session.cores.len(), 1, "a scan alone adds no core to the project");

        page.choose("choose-firmware-cpu-ap0:0xe000e000", &format!("alternate-cpu-ap0:0xe000e000-{M7_ELF}"));
        assert_eq!(page.session(), [(M7.0.into(), M7_ELF.into())], "one CPU alone can be debugged");
        assert!(page.row(TargetSection::Cores).0 && page.row(TargetSection::Firmware).0);
        assert!(!page.shows("free-cpu-ap0:0xe000e000") && page.shows("free-cpu-ap3:0xe000e000"));

        page.choose("choose-firmware-cpu-ap3:0xe000e000", &format!("alternate-cpu-ap3:0xe000e000-{M4_ELF}"));
        let both = [(M7.0.to_owned(), M7_ELF.to_owned()), (M4.0.to_owned(), M4_ELF.to_owned())];
        assert_eq!(page.session(), both);
        let labels: Vec<_> = page.saved().session.cores.iter().map(|core| core.label.clone()).collect();
        assert_eq!(labels, ["Cortex-M7", "Cortex-M4"]);
        assert!(page.row(TargetSection::Firmware).0);
        let (ready, detail) = page.row(TargetSection::Cores);
        assert!(!ready && !detail.contains("Cortex-M7"), "{detail}");
        assert_eq!(detail, "Cortex-M4 (ap3:0xe000e000) has not been read by a scan yet (last scan: did not answer)");
        assert!(page.shows("firmware-scan"), "the next step is on the same page");

        // The M7 has started the M4 now.
        page.scanned(scan(true, &[M7, M4], &chip));
        assert!(page.row(TargetSection::Cores).0);
        assert_eq!(page.session(), both);
        assert!(!page.shows("firmware-scan"));
        // Toolkit knows both CPUIDs, so it says itself whether the M4 can be reached.
        page.scanned(scan(false, &[M7], &chip));
        let (ready, detail) = page.row(TargetSection::Cores);
        assert!(ready && detail.contains("did not answer"), "{detail}");

        let Page { project, .. } = page;
        let mut page = Page::open(project, cx);
        assert_eq!(page.session(), both, "closed and opened again");
        assert!(page.row(TargetSection::Cores).0 && page.shows("cpu-card-application"));
        assert!(!page.shows("free-cpu-ap0:0xe000e000") && !page.shows("free-cpu-ap3:0xe000e000"));
    }

    #[gpui::test]
    fn identical_cpus_keep_their_own_elf_in_every_order_and_under_every_name(cx: &mut TestAppContext) {
        for (first, second) in [
            (("ap0:0xe000e000", "Cortex-M33", Some(0x410f_d214)), ("ap1:0xe000e000", "Cortex-M33", Some(0x410f_d214))),
            (("riscv:dm0/hart0", "RV32", None), ("riscv:dm0/hart1", "RV32", None)),
        ] {
            let mut page = Page::new(&["out/a.elf", "out/b.elf"], cx);
            select_probe(&mut page);
            page.scanned(scan(true, &[second, first], &[]));
            // The second CPU gets its firmware first.
            page.choose(&format!("choose-firmware-cpu-{}", second.0), &format!("alternate-cpu-{}-out/b.elf", second.0));
            page.choose(&format!("choose-firmware-cpu-{}", first.0), &format!("alternate-cpu-{}-out/a.elf", first.0));
            let expected = [(first.0.to_owned(), "out/a.elf".to_owned()), (second.0.to_owned(), "out/b.elf".to_owned())];
            assert_eq!(page.session(), expected);
            let setup = page.setup();
            let labels: std::collections::BTreeSet<_> = setup.session.cores.iter().map(|core| &core.label).collect();
            assert_eq!(labels.len(), 2, "two equal CPUs need two names");
            assert!(labels.iter().any(|label| label.contains(first.0)) && labels.iter().any(|label| label.contains(second.0)));
            assert!(page.row(TargetSection::Cores).0);

            let mut renamed = setup.clone();
            renamed.session.cores.reverse();
            for (core, label) in renamed.session.cores.iter_mut().zip(["Radio", "Control"]) { core.label = label.into(); }
            save_setup_if_current(renamed, Some(&setup)).unwrap();
            let Page { project, .. } = page;
            let mut page = Page::open(project, cx);
            page.scanned(scan(true, &[first, second], &[]));
            assert_eq!(page.session(), expected);
            assert!(page.row(TargetSection::Cores).0);
        }
    }

    #[gpui::test]
    fn firmware_chosen_before_the_scan_gets_its_cpu_afterwards(cx: &mut TestAppContext) {
        let mut page = Page::new(&[M7_ELF, M4_ELF], cx);
        select_probe(&mut page);
        page.choose("found-firmware-application-app", &format!("alternate-application-app-{M4_ELF}"));
        page.choose("choose-firmware-cpu-new", &format!("alternate-cpu-new-{M7_ELF}"));
        assert!(page.shows("cpu-card-application") && page.shows("cpu-card-core-1"));
        let (ready, detail) = page.row(TargetSection::Cores);
        assert!(!ready && detail.contains("Application") && detail.contains("CPU 2"), "{detail}");

        page.scanned(scan(false, &[M7], &[(0, "Cortex-M7"), (3, "Cortex-M4")]));
        assert!(!page.shows("free-cpu-ap0:0xe000e000") && !page.shows("free-cpu-ap3:0xe000e000"), "both files wait for their CPU");
        // Also the CPU that is off can be chosen, and no order decides.
        page.choose("cpu-choice-application", "cpu-route-application-ap3:0xe000e000");
        page.choose("cpu-choice-core-1", "cpu-route-core-1-ap0:0xe000e000");
        assert_eq!(page.session(), [(M7.0.into(), M7_ELF.into()), (M4.0.into(), M4_ELF.into())]);
        page.click("cpu-choice-core-1");
        page.visual.simulate_keystrokes("escape");
        let refused = page.workspace.update(&mut page.visual, |workspace, cx| workspace.map_target_core("core-1".into(), M4.0.into(), cx)).unwrap_err();
        assert!(refused.contains("Application") && refused.contains("Cortex-M4"), "{refused}");
    }

    #[gpui::test]
    fn removing_a_cpu_is_one_click_and_can_be_undone(cx: &mut TestAppContext) {
        let mut page = Page::new(&[M7_ELF, M4_ELF], cx);
        select_probe(&mut page);
        page.scanned(scan(true, &[M7, M4], &[]));
        for (cpu, elf) in [(M7, M7_ELF), (M4, M4_ELF)] {
            assert!(!page.shows("remove-cpu-application"), "the last CPU stays");
            page.choose(&format!("choose-firmware-cpu-{}", cpu.0), &format!("alternate-cpu-{}-{elf}", cpu.0));
        }
        let both = page.saved();
        page.click("remove-cpu-application");
        assert_eq!(page.session(), [(M4.0.into(), M4_ELF.into())]);
        assert!(page.shows("free-cpu-ap0:0xe000e000"), "its CPU is offered again");
        page.click("undo-firmware");
        assert_eq!((page.saved().session, page.saved().local), (both.session, both.local));

        // A core outside the next session keeps its card, so its firmware stays within reach.
        page.workspace.update(&mut page.visual, |workspace, cx| workspace.select_session_core(Some("application".into()), cx)).unwrap();
        assert!(page.shows("cpu-card-application") && page.shows("cpu-card-core-1"));
    }

    #[gpui::test]
    fn the_agent_gives_every_cpu_its_elf_as_the_page_does(cx: &mut TestAppContext) {
        let mut page = Page::new(&[M7_ELF, M4_ELF], cx);
        let status = |page: &Page| page.workspace.read_with(&page.visual, |workspace, _| workspace.agent_setup_status());
        let choose = |page: &mut Page, core_id: &str, elf: &str| page.agent_chooses(core_id, elf, None);
        assert_eq!(status(&page)["next_debug_operation"], "probes", "ELF files of a task build need no Studio build");
        select_probe(&mut page);
        assert_eq!(status(&page)["next_debug_operation"], "scan");
        assert!(choose(&mut page, M7.0, M7_ELF).unwrap_err().contains("bkpt_setup scan"));

        let chip = [(0, "Cortex-M7"), (3, "Cortex-M4")];
        page.scanned(scan(false, &[M7], &chip));
        let cpus = status(&page)["cpus"].clone();
        let brief: Vec<_> = cpus.as_array().unwrap().iter().map(|cpu| (cpu["core_id"].as_str().unwrap(), cpu["answer"].as_str().unwrap(), cpu["needs_firmware"].as_bool().unwrap())).collect();
        assert_eq!(brief, [(M7.0, "ready", true), (M4.0, "not_reached", true)]);
        assert_eq!(status(&page)["next_debug_operation"], "cpu_firmware");
        assert!(choose(&mut page, "ap9:0xe000e000", M4_ELF).unwrap_err().contains("ap9:0xe000e000"));
        choose(&mut page, M4.0, M4_ELF).unwrap();
        choose(&mut page, M7.0, M7_ELF).unwrap();
        let both = [(M7.0.to_owned(), M7_ELF.to_owned()), (M4.0.to_owned(), M4_ELF.to_owned())];
        assert_eq!(page.session(), both);
        let report = status(&page);
        assert_eq!(report["ready_to_debug"], false, "{report}");
        assert!(report["next_debug_operation"].is_null(), "a second scan helps only once the M4 runs: {report}");
        assert!(report["items"].as_array().unwrap().iter().any(|item| item["detail"].as_str().unwrap().contains("Cortex-M4") && item["next"].as_str().unwrap().contains("one more scan")), "{report}");

        page.scanned(scan(true, &[M7, M4], &chip));
        // This computer may have no Toolkit, so only the two lines about CPUs count here.
        assert!(page.row(TargetSection::Cores).0 && page.row(TargetSection::Firmware).0);
        assert!(status(&page)["cpus"].as_array().unwrap().iter().all(|cpu| cpu["needs_firmware"] == false));
        // Another file for a CPU replaces its file and adds no core.
        choose(&mut page, M4.0, M7_ELF).unwrap();
        assert_eq!(page.session(), [(M7.0.into(), M7_ELF.into()), (M4.0.into(), M7_ELF.into())]);
    }

    #[gpui::test]
    fn the_agent_connects_a_file_that_waits_for_its_cpu(cx: &mut TestAppContext) {
        let mut page = Page::new(&["out/a.elf", "out/b.elf"], cx);
        select_probe(&mut page);
        page.choose("found-firmware-application-app", "alternate-application-app-out/a.elf");
        page.choose("choose-firmware-cpu-new", "alternate-cpu-new-out/b.elf");
        page.scanned(scan(true, &[("ap0:0xe000e000", "Cortex-M33", Some(1)), ("ap1:0xe000e000", "Cortex-M33", Some(1))], &[]));
        for (core_id, elf) in [("ap1:0xe000e000", "out/a.elf"), ("ap0:0xe000e000", "out/b.elf")] {
            page.agent_chooses(core_id, elf, None).unwrap();
        }
        assert_eq!(page.setup().session.cores.len(), 2);
        assert_eq!(page.session(), [("ap0:0xe000e000".into(), "out/b.elf".into()), ("ap1:0xe000e000".into(), "out/a.elf".into())]);
    }

    #[gpui::test]
    fn two_cores_that_wait_with_one_file_are_never_told_apart_by_their_order(cx: &mut TestAppContext) {
        let twins = [("ap0:0xe000e000", "Cortex-M33", Some(1)), ("ap1:0xe000e000", "Cortex-M33", Some(1))];
        for reversed in [false, true] {
            let mut page = Page::new(&["out/same.elf"], cx);
            select_probe(&mut page);
            page.choose("found-firmware-application-app", "alternate-application-app-out/same.elf");
            page.choose("choose-firmware-cpu-new", "alternate-cpu-new-out/same.elf");
            if reversed {
                let setup = page.setup();
                let mut other = setup.clone();
                other.session.cores.reverse();
                save_setup_if_current(other, Some(&setup)).unwrap();
                let Page { project, .. } = page;
                page = Page::open(project, cx);
            }
            page.scanned(scan(true, &twins, &[]));
            let refused = page.agent_chooses("ap1:0xe000e000", "out/same.elf", None).unwrap_err();
            assert!(refused.contains("application (Application)") && refused.contains("core-1 (CPU 2)"), "{refused}");
            page.agent_chooses("ap1:0xe000e000", "out/same.elf", Some("application")).unwrap();
            page.agent_chooses("ap0:0xe000e000", "out/same.elf", None).unwrap();
            let setup = page.saved();
            assert_eq!(setup.local.cores[&"application".into()].endpoint.as_deref(), Some("ap1:0xe000e000"));
            assert_eq!(setup.local.cores[&"core-1".into()].endpoint.as_deref(), Some("ap0:0xe000e000"));
        }
    }

    #[gpui::test]
    fn a_choice_that_was_not_saved_does_not_count_as_made(cx: &mut TestAppContext) {
        let mut page = Page::new(&["a.elf", "b.elf"], cx);
        select_probe(&mut page);
        page.scanned(scan(true, &[M7, M4], &[]));
        page.agent_chooses(M7.0, "a.elf", None).unwrap();
        page.disk_full.set(true);
        page.agent_chooses(M7.0, "b.elf", None).unwrap();
        let made = |page: &Page, elf: &str| page.workspace.read_with(&page.visual, |workspace, _| workspace.check_agent_firmware(&page.choice(M7.0, elf, None))).unwrap().1;
        assert!(!made(&page, "b.elf") && made(&page, "a.elf"));
        page.disk_full.set(false);
        page.agent_chooses(M7.0, "b.elf", None).unwrap();
        assert!(made(&page, "b.elf"));
    }

    #[gpui::test]
    fn one_bad_scan_does_not_take_a_known_cpu_away(cx: &mut TestAppContext) {
        let mut page = Page::new(&["a.elf", "b.elf"], cx);
        select_probe(&mut page);
        page.scanned(scan(true, &[M7, M4], &[]));
        page.agent_chooses(M7.0, "a.elf", None).unwrap();
        page.agent_chooses(M4.0, "b.elf", None).unwrap();
        let mut bad = scan(true, &[M7, (M4.0, M4.1, None)], &[]);
        bad["attach_candidates"][1]["available"] = false.into();
        bad["attach_candidates"][1]["reason"] = "no answer".into();
        page.scanned(bad);
        let (ready, detail) = page.row(TargetSection::Cores);
        assert!(ready && detail.contains("no answer"), "{detail}");
        assert_eq!(page.session().len(), 2);
    }

    #[derive(Debug)]
    struct Outputs(std::path::PathBuf, Vec<bkpt_debug_runtime::launch::LaunchImage>);
    impl bkpt_debug_runtime::launch::ImageSet for Outputs {
        fn root(&self) -> &std::path::Path { &self.0 }
        fn label(&self) -> &str { "Debug" }
        fn images(&self) -> &[bkpt_debug_runtime::launch::LaunchImage] { &self.1 }
        fn verify(&self, _: &std::sync::atomic::AtomicBool) -> Result<(), String> { Ok(()) }
        fn editor_path(&self, _: &std::path::Path) -> Option<std::path::PathBuf> { None }
        fn compiled_path(&self, _: &bkpt_debug_model::config::ImageTarget, _: &std::path::Path) -> Result<Option<std::path::PathBuf>, String> { Ok(None) }
    }

    #[gpui::test]
    fn the_cpus_of_a_studio_build_stay_its_cpus(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let project = tempfile::tempdir().unwrap();
        let mut settings: Value = serde_json::from_str(include_str!("../../bkpt_host/src/setup_agent_fixture.json")).unwrap();
        settings.as_object_mut().unwrap().remove("debug");
        let build = settings["build"]["project"].as_object_mut().unwrap();
        build["processors"] = json!([{"id": "control", "label": "Control", "architecture": "arm", "device": "x"}, {"id": "radio", "label": "Radio", "architecture": "arm", "device": "x"}]);
        let image = |core: &str| json!({"coreRole": core, "imageId": "app"});
        build["images"] = json!([{"key": image("control"), "label": "Control"}, {"key": image("radio"), "label": "Radio"}]);
        build["configurations"][0]["images"] = json!([{"image": image("control"), "unit": "firmware", "artifact": "Control"}, {"image": image("radio"), "unit": "firmware", "artifact": "Radio"}]);
        std::fs::create_dir_all(project.path().join(".bkpt")).unwrap();
        std::fs::write(project.path().join(".bkpt/bkpt.json"), settings.to_string()).unwrap();
        for file in ["control.elf", "radio.elf", "extra.elf"] { std::fs::write(project.path().join(file), b"\x7fELF fixture").unwrap(); }

        let mut page = Page::open(project, cx);
        select_probe(&mut page);
        page.scanned(scan(true, &[M7, M4, ("ap5:0xe000e000", "Cortex-M0+", Some(3))], &[]));
        assert!(page.shows("cpu-card-control") && page.shows("cpu-card-radio"));
        let unseen = page.agent_chooses(M4.0, "control.elf", None).unwrap_err();
        assert!(unseen.contains("bkpt_setup build"), "{unseen}");

        let root = page.project.path().to_owned();
        let outputs = ["control", "radio"].map(|core| bkpt_debug_runtime::launch::LaunchImage {
            target: bkpt_debug_model::config::ImageTarget { core_role: core.into(), image_id: "app".into() },
            path: root.join(format!("{core}.elf")), source_path: root.join(format!("{core}.elf")),
            core_label: core.into(), image_label: core.into(), security: None,
        });
        page.workspace.update(&mut page.visual, |workspace, _| workspace.live.available_build =
            Some(bkpt_debug_runtime::launch::LaunchArtifacts::new(std::sync::Arc::new(Outputs(root, outputs.into()))).unwrap()));
        page.agent_chooses(M4.0, "control.elf", None).unwrap();
        page.agent_chooses(M7.0, "radio.elf", None).unwrap();
        let setup = page.saved();
        assert_eq!(setup.session.cores.len(), 2, "no second core for the same output");
        assert!(setup.session.cores.iter().all(|core| bkpt_debug_runtime::launch::follows_build(&core.images[0])));
        assert_eq!(setup.local.cores[&"control".into()].endpoint.as_deref(), Some(M4.0));
        assert_eq!(setup.local.cores[&"radio".into()].endpoint.as_deref(), Some(M7.0));

        // The build puts its cores back with every save, so only the added one can go.
        page.choose("choose-firmware-cpu-ap5:0xe000e000", "alternate-cpu-ap5:0xe000e000-extra.elf");
        assert!(!page.shows("remove-cpu-control") && !page.shows("remove-cpu-radio") && page.shows("remove-cpu-core-1"));
        let refused = page.workspace.update(&mut page.visual, |workspace, cx| workspace.remove_cpu(&"radio".into(), cx)).unwrap_err();
        assert!(refused.contains("Radio") && page.saved().local.cores[&"radio".into()].endpoint.is_some(), "{refused}");
        page.click("remove-cpu-core-1");
        assert_eq!(page.saved().session.cores.len(), 2);
    }

    #[gpui::test]
    fn the_only_cpu_needs_no_choice(cx: &mut TestAppContext) {
        let mut page = Page::new(&["build/app/main.elf"], cx);
        select_probe(&mut page);
        page.scanned(scan(true, &[M4], &[]));
        assert!(page.shows("cpu-card-application") && !page.shows("free-cpu-ap3:0xe000e000") && !page.shows("firmware-scan"));
        page.choose("found-firmware-application-app", "alternate-application-app-build/app/main.elf");
        assert_eq!(page.session(), [(M4.0.into(), "build/app/main.elf".into())]);
        assert!(page.row(TargetSection::Cores).0 && page.row(TargetSection::Firmware).0);
    }

    #[test]
    fn replay_distinguishes_an_unchecked_path_from_a_missing_file() {
        let path = "firmware/app.elf";
        assert_eq!(recorded_firmware_label(path, None), "Recorded path (unchecked) · firmware/app.elf");
        assert_eq!(recorded_firmware_label(path, Some(false)), "File not found: firmware/app.elf");
        assert_eq!(recorded_firmware_label(path, Some(true)), "Recorded · firmware/app.elf");
    }
}
