// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{DebugEvent, DebugWorkspace};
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

    /// Tools selects an instance without changing the simulator profile's architecture.
    pub fn select_simulator(&mut self, id: &str, cx: &mut Context<Self>) -> Result<(), String> {
        self.select_simulator_architecture(id, None, cx)
    }

    fn select_simulator_architecture(&mut self, id: &str, arch: Option<&str>, cx: &mut Context<Self>) -> Result<(), String> {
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
        if setup.uses_simulator() && setup.local.hardware.simulator == id
            && arch.is_none_or(|arch| setup.target_architecture() == arch)
        {
            return Ok(());
        }
        match arch {
            Some(arch) => setup.select_simulator(&instance, arch)?,
            None => setup.use_registered_simulator(&instance)?,
        }
        self.target_changed(cx);
        Ok(())
    }

    // Provider summaries do not advertise supported architectures. Never claim
    // that an installed simulator supports an architecture based on its name.
    fn confirm_simulator(
        &mut self,
        id: String,
        arch: &'static str,
        architecture: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(before) = self.live.setup.clone() else { return; };
        let Some(instance) = before.app_simulators.iter().find(|item| item.id == id) else { return; };
        if before.uses_simulator() && before.local.hardware.simulator == id && before.target_architecture() == arch {
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Use {} for {architecture}?", instance.label),
            Some("Toolkit checks simulator support at launch. Changing the simulator architecture clears its MCU and GDB override. Hardware settings stay in the hardware profile."),
            &["Cancel", "Use simulator"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(1) { return; }
            this.update(cx, |this, cx| {
                if this.live.setup.as_ref() != Some(&before) { return; }
                if let Err(reason) = this.select_simulator_architecture(&id, Some(arch), cx) {
                    this.live.snapshot.record_error(reason);
                    cx.notify();
                }
            }).log_err();
        }).detach();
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
        self.live.target_section = Some(crate::live_targets::TargetSection::Probe);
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
        let current_arch = setup.target_architecture().to_owned();
        let architectures = [("cortex-m", "Arm Cortex-M"), ("riscv", "RISC-V")];
        let mut selected = setup.target_label();
        if setup.uses_simulator() {
            if let Some((_, label)) = architectures.iter().find(|(id, _)| *id == current_arch) {
                selected = format!("{label} · {selected}");
            }
        }
        let choices = setup.target_choices();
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
            .when(compact, |button| button.tooltip(format!("Connection: {selected}")))
            .dropdown_menu(move |mut menu, _, _| {
                for bkpt_debug_runtime::TargetChoice { architecture: arch, probe_kind: probe, label } in choices.clone() {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(simulator.is_none() && label == selected)
                            .on_click(move |_, _, cx| {
                                weak.update(cx, |this, cx| {
                                    if let Err(reason) = this.select_architecture(&arch, &probe, cx) {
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
                    for (arch, architecture) in architectures {
                        let weak = weak.clone();
                        let simulator_id = simulator_id.clone();
                        let checked = simulator.as_deref() == Some(simulator_id.as_str()) && current_arch == arch;
                        menu = menu.item(
                            PopupMenuItem::new(format!("{architecture} · Simulator · {label}…"))
                                .checked(checked)
                                .on_click(move |_, window, cx| {
                                    weak.update(cx, |this, cx| {
                                        this.confirm_simulator(simulator_id.clone(), arch, architecture, window, cx);
                                    }).log_err();
                                }),
                        );
                    }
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

#[cfg(test)]
mod tests {
    use gpui::AppContext;

    #[gpui::test]
    fn switching_from_riscv_hardware_preserves_saved_arm_simulator_until_confirmed(
        cx: &mut gpui::TestAppContext,
    ) {
        let instance = bkpt_debug_runtime::app_settings::SimulatorInstance {
            id: "bench".into(),
            provider: "fixture".into(),
            label: "Bench".into(),
            executable: "sim".into(),
            ..Default::default()
        };
        let mut setup = bkpt_debug_runtime::config::Setup::draft(std::env::temp_dir());
        setup.app_simulators.push(instance.clone());
        setup.select_simulator(&instance, "cortex-m").unwrap();
        setup.session.simulator = Some(bkpt_debug_model::config::SimulatorTarget {
            mcu: "virtual-arm".into(),
            board: None,
        });
        setup.local.hardware.gdb = "arm-gdb".into();
        setup.select_target("riscv", "ftdi").unwrap();
        setup.local.hardware.gdb = "riscv-gdb".into();
        let entity = cx.new(|_| crate::DebugWorkspace::new());
        entity.update(cx, |ws, _| ws.live.setup = Some(setup.clone()));
        let window = cx.add_window(|_, _| gpui::Empty);
        cx.update_window(window.into(), |_, window, cx| {
            entity.update(cx, |ws, cx| {
                ws.confirm_simulator("bench".into(), "riscv", "RISC-V", window, cx);
            });
        }).unwrap();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        entity.update(cx, |ws, cx| {
            assert_eq!(ws.live.setup.as_ref(), Some(&setup));
            ws.select_simulator("bench", cx).unwrap();
            let saved = ws.live.setup.as_ref().unwrap();
            assert_eq!(saved.target_architecture(), "cortex-m");
            assert_eq!(saved.simulator_mcu(), Some("virtual-arm"));
            assert_eq!(saved.local.hardware.gdb, "arm-gdb");
            let mut restored = saved.clone();
            restored.select_target("riscv", "ftdi").unwrap();
            assert_eq!(restored.local.hardware.gdb, "riscv-gdb");
        });
    }
}
