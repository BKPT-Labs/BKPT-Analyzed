// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{DebugEvent, DebugWorkspace};
use bkpt_debug_runtime::TARGET_CHOICES;
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
    Disableable, Sizable,
};
use util::ResultExt;
use va_gpui_kit::theme::Palette;

impl DebugWorkspace {
    fn target_change_blocker(&self) -> Option<String> {
        (self.recordings.active()
            || self.live.snapshot.connection.is_some()
            || self.live.snapshot.busy.is_some()
            || self.live.editing
            || self.live.flash_editor.is_some()
            || self.live.saving)
            .then(|| "Disconnect and finish editing before changing the target".to_owned())
    }

    pub fn select_architecture(
        &mut self,
        arch: &str,
        probe: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(reason) = self.target_change_blocker() {
            return Err(reason);
        }
        let setup = self.live.setup.as_mut().ok_or("Open a project first")?;
        if setup.local.hardware.architecture == arch && setup.local.hardware.probe_kind == probe {
            return Ok(());
        }
        setup.select_target(arch, probe)?;
        self.target_changed(cx);
        Ok(())
    }

    /// Make a registered simulator the target. It debugs the architecture the
    /// project already uses, Cortex-M for a fresh project; Toolkit refuses a
    /// provider that does not serve it when the session opens.
    pub fn select_simulator(&mut self, id: &str, cx: &mut Context<Self>) -> Result<(), String> {
        if let Some(reason) = self.target_change_blocker() {
            return Err(reason);
        }
        let setup = self.live.setup.as_mut().ok_or("Open a project first")?;
        let instance = setup
            .app_simulators
            .iter()
            .find(|simulator| simulator.id == id)
            .cloned()
            .ok_or_else(|| format!("The simulator '{id}' is not registered on this computer"))?;
        if setup.uses_simulator() && setup.local.hardware.simulator == id {
            return Ok(());
        }
        let arch = if setup.local.hardware.architecture.is_empty() {
            "cortex-m".to_owned()
        } else {
            setup.local.hardware.architecture.clone()
        };
        setup.select_simulator(&instance, &arch)?;
        self.target_changed(cx);
        Ok(())
    }

    /// Discovery and capability state describe the previous target.
    fn target_changed(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.live.setup.clone() else {
            return;
        };
        self.live.snapshot.scan = None;
        self.live.snapshot.discovered_setup = None;
        self.live.snapshot.target_capabilities = None;
        self.live.snapshot.architecture = None;
        self.live.applied_scan = None;
        self.live.simulator_providers_requested = false;
        self.live.form = None;
        self.live.snapshot.error = None;
        self.live.saving = true;
        cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
        cx.notify();
    }

    /// Setup > Probe, where a simulated target's launch options load and are
    /// explained.
    pub(crate) fn open_simulator_options(&mut self, cx: &mut Context<Self>) {
        self.live.target_section = Some(crate::live_targets::TargetSection::Probe);
        self.open_setup(cx);
        self.live.simulator_providers_requested = false;
        self.load_simulator_options(cx);
        cx.notify();
    }

    pub(crate) fn open_simulators(&mut self, cx: &mut Context<Self>) {
        self.live.target_section = Some(crate::live_targets::TargetSection::Simulators);
        self.show_external_tools = true;
        self.tool_section = crate::workspace::ToolSection::Simulators;
        self.reveal_panel(crate::PanelKind::Targets, cx);
        self.ensure_simulator_providers(cx);
        cx.notify();
    }

    pub(crate) fn architecture_choice(
        &self,
        id: &'static str,
        compact: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(setup) = &self.live.setup else {
            return div().into_any_element();
        };
        let selected = setup.target_label();
        let simulator = setup
            .uses_simulator()
            .then(|| setup.local.hardware.simulator.clone());
        let simulators: Vec<(String, String)> = setup
            .app_simulators
            .iter()
            .map(|simulator| (simulator.id.clone(), simulator.label.clone()))
            .collect();
        // The chosen simulator's launch switches, the same choices Setup > Probe
        // shows.
        let options: Vec<(String, String, bool)> = self
            .simulator_provider()
            .map(|provider| {
                provider
                    .options
                    .iter()
                    .map(|option| (option.id.clone(), option.label.clone(), setup.simulator_option(option)))
                    .collect()
            })
            .unwrap_or_default();
        let provider_name = self.simulator_provider().map(|provider| provider.name.clone());
        // Options not listed yet (or listing failed): offer the place that loads
        // and explains them rather than silently showing nothing.
        let options_unavailable = simulator.is_some() && self.simulator_provider().is_none();
        let weak = cx.weak_entity();
        Button::new(id)
            .ghost()
            .small()
            .debug_selector(move || id.into())
            .when(compact, |button| button.child(crate::transport::transport_glyph("icons/bkpt_chip.svg")))
            .when(!compact, |button| button.label(selected.clone()))
            .dropdown_caret(true)
            .text_color(p.text)
            .disabled(
                self.live.snapshot.connection.is_some()
                    || self.live.snapshot.busy.is_some()
                    || self.live.editing || self.live.saving,
            )
            .tooltip(
                format!("Target: {selected}. Choose an architecture and probe, or a registered simulator."),
            )
            .dropdown_menu(move |mut menu, _, _| {
                for &(arch, probe, label) in TARGET_CHOICES {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(simulator.is_none() && label == selected)
                            .on_click(move |_, _, cx| {
                                weak.update(cx, |this, cx| {
                                    if let Err(reason) = this.select_architecture(arch, probe, cx) {
                                        this.live.snapshot.record_error(reason);
                                        cx.notify();
                                    }
                                })
                                .log_err();
                            }),
                    );
                }
                menu = menu.separator();
                for (simulator_id, label) in &simulators {
                    let weak = weak.clone();
                    let simulator_id = simulator_id.clone();
                    let checked = simulator.as_deref() == Some(simulator_id.as_str());
                    menu = menu.item(
                        PopupMenuItem::new(format!("Simulator · {label}"))
                            .checked(checked)
                            .on_click(move |_, _, cx| {
                                weak.update(cx, |this, cx| {
                                    if let Err(reason) = this.select_simulator(&simulator_id, cx) {
                                        this.live.snapshot.record_error(reason);
                                        cx.notify();
                                    }
                                })
                                .log_err();
                            }),
                    );
                }
                if let Some(name) = provider_name.as_ref().filter(|_| !options.is_empty()) {
                    menu = menu.separator().label(format!("{name} options"));
                    for (option_id, label, on) in &options {
                        let weak = weak.clone();
                        let option_id = option_id.clone();
                        let on = *on;
                        menu = menu.item(PopupMenuItem::new(label.clone()).checked(on).on_click(
                            move |_, _, cx| {
                                weak.update(cx, |this, cx| {
                                    if let Err(reason) = this.set_simulator_option(&option_id, !on, cx) {
                                        this.live.snapshot.record_error(reason);
                                        cx.notify();
                                    }
                                })
                                .log_err();
                            },
                        ));
                    }
                    menu = menu.separator();
                }
                if options_unavailable {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new("Simulator launch options…").on_click(
                        move |_, _, cx| {
                            weak.update(cx, |this, cx| this.open_simulator_options(cx)).log_err();
                        },
                    ));
                }
                let weak = weak.clone();
                menu.item(
                    PopupMenuItem::new(if simulators.is_empty() {
                        "Add a simulator…"
                    } else {
                        "Manage simulators…"
                    })
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.open_simulators(cx)).log_err();
                    }),
                )
            })
            .into_any_element()
    }
}
