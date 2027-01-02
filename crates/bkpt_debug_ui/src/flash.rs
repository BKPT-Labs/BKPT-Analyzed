// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{DebugEvent, DebugWorkspace, live_targets::TargetSection};
use bkpt_debug_runtime::{
    config::Setup,
    flash::{self, FlashPlan, FlashProfile},
};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    dialog::DialogButtonProps,
    IconName,
    menu::{DropdownMenu, PopupMenuItem},
    notification::Notification,
};
use util::ResultExt;
use va_gpui_kit::theme::{current_palette, sp};

mod editor;
pub(crate) use editor::{FlashEditor, FlashListState};

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FlashPreferences {
    last: Option<String>,
    approved: std::collections::BTreeMap<String, String>,
}

impl FlashPreferences {
    pub(crate) fn retain_commands(&mut self, setup: &Setup) {
        let Ok(profiles) = flash::profiles(setup) else { return };
        let exists = |name: &String| profiles.iter().any(|p| &p.name == name);
        self.approved.retain(|name, _| exists(name));
        if !self.last.as_ref().is_some_and(exists) {
            self.last = None;
        }
    }

    fn selected<'a>(&self, profiles: &'a [FlashProfile]) -> Option<&'a FlashProfile> {
        match profiles {
            [only] => Some(only),
            _ => profiles.iter().find(|p| self.last.as_ref() == Some(&p.name)),
        }
    }

    fn skips_confirmation(&self, plan: &FlashPlan) -> bool {
        self.approved.get(&plan.profile.name)
            .is_some_and(|key| plan.confirmation_key().as_ref() == Some(key))
    }
}


/// Whether `profile` programs an image that Studio's build supplies, which
/// "Build for debug or flash" must prepare before the command can run.
pub fn uses_build_managed_image(setup: &Setup, profile: &FlashProfile) -> bool {
    setup.session.cores.iter().any(|core| {
        core.images.iter().any(|image| {
            bkpt_debug_runtime::launch::follows_build(image)
                && profile.image_references().any(|reference| reference.split_once('/') == Some((&core.role.0, &image.id.0)))
        })
    })
}

/// Every `${image:core/image}` placeholder names a configured core and image.
fn check_image_references(setup: &Setup, profile: &FlashProfile) -> Result<(), String> {
    for reference in profile.image_references() {
        let known = reference.split_once('/').is_some_and(|(role, id)| {
            setup
                .session
                .core(&role.into())
                .is_some_and(|core| core.images.iter().any(|image| image.id.0 == id))
        });
        if !known {
            let configured = setup
                .session
                .cores
                .iter()
                .flat_map(|core| core.images.iter().map(move |image| format!("${{image:{}/{}}}", core.role.0, image.id.0)))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!("${{image:{reference}}} is not a configured core and image. Configured: {configured}"));
        }
    }
    Ok(())
}

impl DebugWorkspace {
    fn check_flash_targets(&self, setup: &Setup, profile: &FlashProfile) -> Result<(), String> {
        if profile.image_references().next().is_none() { return Ok(()); }
        if setup.has_draft_firmware() {
            let next = self.live.next_launch.as_ref().map(|build| build.follow_guidance(setup))
                .unwrap_or_else(|| "Run bkpt_setup build to prepare project firmware.".into());
            return Err(format!("The initial CPU has no selected firmware. {next} Or choose an ELF in Setup > Debug > CPUs & firmware."));
        }
        check_image_references(setup, profile).map_err(|error| {
            if let Some(build) = &self.live.next_launch {
                format!("{error}. {}", build.follow_guidance(setup))
            } else {
                format!("{error}. Run bkpt_setup build and use the image IDs from status.")
            }
        })
    }

    /// Saving a command template is separate from checking its files before use.
    fn check_flash_files(&self, plan: &FlashPlan) -> Result<(), String> {
        let files = &self.live.file_readiness;
        for image in &plan.images {
            if files.pending {
                return Err("Studio is checking firmware files. Wait for bkpt_setup status.".into());
            }
            if files.found.get(&image.path) != Some(&true) {
                return Err(format!("Missing ELF for {}/{} at {}. Choose an existing ELF or run bkpt_setup build.",
                    image.target.core_role.0, image.target.image_id.0, image.path.display()));
            }
        }
        Ok(())
    }

    pub fn validate_agent_flash_command(&self, profile: &FlashProfile) -> Result<(), String> {
        let setup = self.live.setup.as_ref().ok_or("Open the project in Setup first")?;
        if setup.uses_simulator() {
            return Err("Flashing is unavailable on a simulated target. Select a hardware probe first".into());
        }
        profile.validate()?;
        self.check_flash_targets(setup, profile)
    }

    /// Adds the flash command, or replaces the one with the same name, through
    /// the same save as the inline flash editor.
    pub fn agent_save_flash_command(&mut self, profile: FlashProfile, cx: &mut Context<Self>) -> Result<(), String> {
        if self.live.flash_editor.is_some() {
            return Err("Save or cancel the flash command edit in Tools first.".into());
        }
        self.validate_agent_flash_command(&profile)?;
        let setup = self.live.setup.as_ref().ok_or("Open the project in Setup first")?;
        let previous = flash::profiles(setup)?
            .into_iter()
            .find(|existing| existing.name == profile.name);
        self.save_flash_profile(previous.as_ref(), Some(profile), cx)
    }

    /// The flash commands and whether `bkpt_debug flash` would run one now.
    pub fn agent_flash_status(&self) -> serde_json::Value {
        let Some(setup) = self.live.setup.as_ref() else {
            return serde_json::json!({"ready": false, "next": "Open the project in Setup first"});
        };
        if setup.uses_simulator() {
            return serde_json::json!({"ready": false, "next": "Flashing is unavailable on a simulated target"});
        }
        let profiles = match flash::profiles(setup) {
            Ok(profiles) => profiles,
            Err(error) => return serde_json::json!({"ready": false, "detail": error, "next": "Replace the invalid flash command with bkpt_setup flash_command"}),
        };
        let commands = profiles
            .iter()
            .map(|profile| {
                let (ready, next) = match self.flash_plan_among(profile, &profiles)
                    .and_then(|plan| self.check_flash_files(&plan)) {
                    Ok(_) => (true, String::new()),
                    Err(_) if uses_build_managed_image(setup, profile) && self.live.next_launch.is_none() => (
                        false,
                        "Run bkpt_setup build to produce the firmware. bkpt_setup prepare also builds all firmware.".to_owned(),
                    ),
                    Err(error) => (false, error),
                };
                let named = profile.image_references().next().is_some();
                serde_json::json!({
                    "name": profile.name, "executable": profile.executable, "arguments": profile.arguments,
                    "note": (!named).then_some("Names no image. The command decides itself what it writes: Studio cannot check those files, and the ELF chosen for a CPU does not change them."),
                    "probe": profile.probe.as_ref().map(|probe| serde_json::json!({"probe_kind": probe.kind, "serial": probe.serial})),
                    "ready": ready, "next": next,
                })
            })
            .collect::<Vec<_>>();
        let ready = commands.iter().any(|command| command["ready"] == true);
        let next = if profiles.is_empty() {
            "No flash command. Find a command line programmer installed on this computer, then add a command with bkpt_setup flash_command".into()
        } else if ready {
            serde_json::Value::from("")
        } else {
            commands.first().map(|command| command["next"].clone()).unwrap_or_default()
        };
        serde_json::json!({"ready": ready, "commands": commands, "next": next})
    }

    pub fn set_flash_cancel(
        &mut self,
        cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        cx: &mut Context<Self>,
    ) {
        self.live.flash_cancel = cancel;
        cx.notify();
    }

    fn flash_plan(&self, profile: &FlashProfile) -> Result<FlashPlan, String> {
        let setup = self.live.setup.as_ref().ok_or("Open a project first")?;
        self.flash_plan_among(profile, &flash::profiles(setup)?)
    }

    /// `flash_plan` against profiles the caller already parsed from the
    /// current setup, so a list of commands is parsed once, not per command.
    fn flash_plan_among(&self, profile: &FlashProfile, profiles: &[FlashProfile]) -> Result<FlashPlan, String> {
        if self.live.snapshot.debug_probe_reserved
            && self.live.snapshot.phase == bkpt_debug_runtime::Phase::Failed
        {
            return Err(
                "Use End session to release the probe after the failed debug operation".into(),
            );
        }
        if self.live.flash_editor.is_some() {
            return Err("Save or cancel the flash command edit in Tools first.".into());
        }
        if self.live.flash_cancel.is_some() {
            return Err("A flash command is running".into());
        }
        if self.recordings.active()
            || self.live.editing
            || self.live.saving
            || self.live.snapshot.busy.is_some()
            || self.live.snapshot.connection.is_some()
        {
            return Err("End the debug session and finish editing before flashing".into());
        }
        let setup = self.live.setup.as_ref().ok_or("Open a project first")?;
        if !profiles.contains(profile) {
            return Err("Flash profile changed. Reopen Flash.".into());
        }
        self.check_flash_targets(setup, profile)?;
        profile.plan(setup, self.live.next_launch.as_ref())
    }

    /// The plan the toolbar's Flash would preview for this command, for a caller
    /// that runs it without the preview dialog.
    pub fn agent_flash_plan(&self, requested: Option<&str>) -> Result<FlashPlan, String> {
        let setup = self.live.setup.as_ref().ok_or("Open a project in Setup first")?;
        if setup.uses_simulator() {
            return Err("Flashing is unavailable on a simulated target. Select a hardware probe in Setup".into());
        }
        let profiles = flash::profiles(setup)?;
        let profile = flash::select_profile(profiles.clone(), requested)?;
        self.flash_plan_among(&profile, &profiles)
    }

    /// Both the toolbar and agent report the command once the host starts it.
    pub fn remember_flash(&mut self, plan: &FlashPlan, skip_confirmation: Option<bool>, cx: &mut Context<Self>) {
        if !self.live.setup.as_ref().is_some_and(|setup| setup.root == plan.root) {
            return;
        }
        let prefs = &mut self.live.flash_preferences;
        if skip_confirmation.is_none() && prefs.last.as_ref() == Some(&plan.profile.name) {
            return;
        }
        prefs.last = Some(plan.profile.name.clone());
        if let Some(skip) = skip_confirmation {
            match plan.confirmation_key().filter(|_| skip) {
                Some(key) => { prefs.approved.insert(plan.profile.name.clone(), key); }
                None => { prefs.approved.remove(&plan.profile.name); }
            }
        }
        self.save_layout();
        cx.notify();
    }

    fn open_flash_settings(&mut self, cx: &mut Context<Self>) {
        self.open_setup(cx);
        self.tool_section = crate::workspace::ToolSection::Flash;
        self.show_external_tools = true;
        cx.notify();
    }

    pub(crate) fn flash_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.live.flash_cancel.is_some();
        let disabled = !running && self.live.setup.as_ref().is_none_or(Setup::uses_simulator);
        let profiles = self.live.setup.as_ref().and_then(|setup| flash::profiles(setup).ok()).unwrap_or_default();
        let chosen = self.live.flash_preferences.selected(&profiles).cloned();
        let run = crate::transport_icon_button("transport-flash-run", "icons/bolt_outlined.svg")
            .debug_selector(|| "transport-flash-run".into())
            .disabled(disabled || running)
            .tooltip(if running { "Flashing…".into() }
                else if disabled { "Flash requires a hardware target".into() }
                else if let Some(profile) = &chosen { format!("Flash with {}", profile.name) }
                else if profiles.is_empty() { "Set up a flash command".into() }
                else { "Choose a flash command".into() });
        let primary = if let Some(profile) = chosen {
            run.on_click(cx.listener(move |view, _, window, cx| {
                view.run_flash_command(&profile, false, window, cx);
            })).into_any_element()
        } else if profiles.is_empty() {
            run.on_click(cx.listener(|view, _, _, cx| view.open_flash_settings(cx))).into_any_element()
        } else {
            self.flash_options(run, cx)
        };
        let options = Button::new("transport-flash").ghost().xsmall()
            .icon(IconName::ChevronDown).disabled(disabled)
            .when(running, |button| button.label("Flashing…"))
            .tooltip(if running { "Cancel flash command" } else { "Flash commands and settings" });
        div().flex().items_center().child(primary)
            .child(div().w(sp(1.)).h(sp(16.)).bg(current_palette(cx).border))
            .child(self.flash_options(options, cx)).into_any_element()
    }

    fn flash_options(&self, button: Button, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.weak_entity();
        button
            .dropdown_menu(move |mut menu, _, cx| {
                menu = menu.scrollable(true);
                if let Some(cancel) = owner
                    .upgrade()
                    .and_then(|view| view.read(cx).live.flash_cancel.clone())
                {
                    return menu.item(
                        PopupMenuItem::element(|_, _| {
                            div()
                                .debug_selector(|| "flash-cancel-command".into())
                                .child("Cancel flash command")
                        })
                        .on_click(move |_, _, _| {
                            cancel.store(true, std::sync::atomic::Ordering::Release)
                        }),
                    );
                }
                let profiles = owner
                    .upgrade()
                    .and_then(|view| view.read(cx).live.setup.as_ref().map(flash::profiles));
                match profiles {
                    Some(Ok(profiles)) => {
                        for profile in profiles {
                            let view = owner.clone();
                            let build_profile = profile.clone();
                            let build_view = owner.clone();
                            let build_root = owner.upgrade().and_then(|view| {
                                let setup = view.read(cx).live.setup.as_ref()?;
                                uses_build_managed_image(setup, &profile)
                                    .then(|| setup.root.clone())
                            });
                            let name = profile.name.clone();
                            menu = menu.item(
                                PopupMenuItem::element(move |_, _| {
                                    let selector = format!("flash-profile-{name}");
                                    div()
                                        .debug_selector(move || selector.clone())
                                        .child(format!("{name}…"))
                                })
                                .on_click(move |_, window, cx| {
                                    view.update(cx, |view, cx| {
                                        view.run_flash_command(&profile, false, window, cx)
                                    })
                                    .log_err();
                                }),
                            );
                            if let Some(root) = build_root {
                                menu = menu.item(
                                    PopupMenuItem::new(format!(
                                        "Build & review {}…",
                                        build_profile.name
                                    ))
                                    .on_click(
                                        move |_, _, cx| {
                                            build_view
                                                .update(cx, |_, cx| {
                                                    cx.emit(DebugEvent::BuildForFlash(
                                                        root.clone(),
                                                        build_profile.clone(),
                                                    ))
                                                })
                                                .log_err();
                                        },
                                    ),
                                );
                            }
                        }
                    }
                    Some(Err(error)) => menu = menu.item(PopupMenuItem::new(error).disabled(true)),
                    None => {}
                }
                let settings_owner = owner.clone();
                menu = menu.item(PopupMenuItem::element(|_, _| {
                    div().debug_selector(|| "flash-commands-shortcut".into()).child("Edit flash commands…")
                }).on_click(move |_, _, cx| {
                    settings_owner.update(cx, |view, cx| view.open_flash_settings(cx)).log_err();
                }));
                let owner = owner.clone();
                menu.item(
                    PopupMenuItem::element(|_, _| {
                        div()
                            .debug_selector(|| "flash-settings-shortcut".into())
                            .child("Firmware settings…")
                    })
                    .on_click(move |_, _, cx| {
                        owner
                            .update(cx, |view, cx| {
                                view.live.target_section = Some(TargetSection::Firmware);
                                view.open_setup(cx);
                            })
                            .log_err();
                    }),
                )
            })
            .into_any_element()
    }

    pub fn run_flash_command(
        &mut self,
        profile: &FlashProfile,
        review: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plan = match self.flash_plan(profile) {
            Ok(plan) => plan,
            Err(error) => {
                window.push_notification(Notification::error(error), cx);
                return;
            }
        };
        let approved = self.live.flash_preferences.skips_confirmation(&plan);
        if approved && !review {
            cx.emit(DebugEvent::Flash { plan, skip_confirmation: None });
            return;
        }
        let skip = std::rc::Rc::new(std::cell::Cell::new(approved));
        let view = cx.weak_entity();
        let profile = profile.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            let skip = skip.clone();
            let toggle = skip.clone();
            let profile = profile.clone();
            let view = view.clone();
            let preview = plan.clone();
            let mut body = div()
                .flex()
                .flex_col()
                .gap(sp(6.))
                .child(format!("{} · {}", plan.kind, plan.serial))
                .child(format!("Working directory · {}", plan.root.display()));
            for image in &plan.images {
                body = body.child(format!(
                    "{} / {} · {}",
                    image.target.core_role.0,
                    image.target.image_id.0,
                    image.path.display()
                ));
            }
            if plan.images.is_empty() {
                body = body.child("The script selects its own firmware.");
            }
            body = body.child(editor::command_line(&plan, cx));
            dialog
                .title(format!("Flash with {}", profile.name))
                .child(
                    div()
                        .id("flash-preview-details")
                        .max_h(window.viewport_size().height * 0.5)
                        .overflow_y_scroll()
                        .child(body),
                )
                .child(crate::workspace::checkbox("flash-skip-confirmation",
                    "Do not show again for this command and target", skip.get(), &current_palette(cx))
                    .on_click(move |checked, window, _| {
                        toggle.set(*checked);
                        window.refresh();
                    }))
                .confirm()
                .button_props(DialogButtonProps::default().ok_text("Flash"))
                .on_ok(move |_, window, cx| {
                    let result = view.update(cx, |view, cx| {
                        let current = view.flash_plan(&profile)?;
                        if current != preview {
                            return Err(
                                "Firmware or probe selection changed. Reopen Flash.".to_owned()
                            );
                        }
                        cx.emit(DebugEvent::Flash { plan: current, skip_confirmation: Some(skip.get()) });
                        Ok(())
                    });
                    match result {
                        Ok(Ok(())) => true,
                        Ok(Err(error)) => {
                            window.push_notification(Notification::error(error), cx);
                            false
                        }
                        Err(_) => false,
                    }
                })
        });
    }

    fn save_flash_profile(
        &mut self,
        previous: Option<&FlashProfile>,
        next: Option<FlashProfile>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let mut setup = self.live.setup.clone().ok_or("Open a project first")?;
        let mut profiles = flash::profiles(&setup)?;
        let index = if let Some(previous) = previous {
            Some(
                profiles
                    .iter()
                    .position(|old| old == previous)
                    .ok_or("The flash profile changed. Reopen its settings.")?,
            )
        } else {
            None
        };
        if let Some(new) = next {
            new.validate()?;
            self.check_flash_targets(&setup, &new)?;
            if profiles
                .iter()
                .enumerate()
                .any(|(i, p)| Some(i) != index && p.name == new.name)
            {
                return Err("Choose a unique profile name".into());
            }
            if let Some(index) = index {
                profiles[index] = new;
            } else {
                profiles.push(new);
            }
        } else if let Some(index) = index {
            profiles.remove(index);
        }
        setup.local.extra.insert(
            "flashProfiles".into(),
            serde_json::to_value(profiles).map_err(|e| e.to_string())?,
        );
        self.save_firmware_choice(
            setup,
            self.live.next_launch.clone(),
            self.live.single_core.clone(),
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{check_image_references, uses_build_managed_image};
    use crate::DebugWorkspace;
    use bkpt_debug_runtime::{
        config::Setup,
        flash::{FlashProbe, FlashProfile},
    };

    fn with_profiles(setup: &mut Setup, profiles: &[FlashProfile]) {
        setup
            .local
            .extra
            .insert("flashProfiles".into(), serde_json::to_value(profiles).unwrap());
    }

    #[gpui::test]
    fn saved_command_list_tracks_target_preferences_and_availability(cx: &mut gpui::TestAppContext) {
        use crate::workspace::ToolSection;
        cx.update(gpui_component::init);
        cx.update(|cx| {
            let mut view = DebugWorkspace::new();
            view.live.setup = Some(Setup::draft(std::env::temp_dir()));
            view.show_external_tools = true;
            view.tool_section = ToolSection::Flash;
            let list = super::FlashListState::capture(&view, cx).unwrap();
            assert!(list.unchanged(&view, cx));
            view.live.saving = true;
            assert!(!list.unchanged(&view, cx));
            view.live.saving = false;
            view.live.flash_preferences.last = Some("Alternate".into());
            assert!(!list.unchanged(&view, cx));
            view.live.flash_preferences = Default::default();
            assert!(list.unchanged(&view, cx));
            view.tool_section = ToolSection::Simulators;
            assert!(!list.unchanged(&view, cx));
            assert!(super::FlashListState::capture(&view, cx).is_none());
            view.tool_section = ToolSection::Flash;
            view.live.setup.as_mut().unwrap().local.hardware.board = "another-target".into();
            assert!(!list.unchanged(&view, cx));
        });
    }

    #[test]
    fn toolbar_selection_is_explicit_and_confirmation_follows_the_command_and_target() {
        let mut setup = Setup::draft(std::env::temp_dir());
        let first = FlashProfile {
            name: "App".into(), executable: "programmer".into(),
            arguments: vec!["${probeSerial}".into(), "file with spaces".into()],
            probe: Some(FlashProbe { kind: "test".into(), serial: "123".into() }),
        };
        let second = FlashProfile { name: "Peer".into(), ..first.clone() };
        let profiles = [first.clone(), second.clone()];
        let mut prefs = super::FlashPreferences::default();
        assert!(prefs.selected(&profiles).is_none());
        assert_eq!(prefs.selected(&profiles[..1]), Some(&first));
        prefs.last = Some(second.name.clone());
        assert_eq!(prefs.selected(&profiles), Some(&second));
        let plan = second.plan(&setup, None).unwrap();
        assert!(!prefs.skips_confirmation(&plan));
        prefs.approved.insert(second.name.clone(), plan.confirmation_key().unwrap());
        let mut prefs: super::FlashPreferences = serde_json::from_value(serde_json::to_value(prefs).unwrap()).unwrap();
        assert!(prefs.skips_confirmation(&plan));
        assert!(!prefs.skips_confirmation(&first.plan(&setup, None).unwrap()));
        let mut changed = second.clone();
        changed.arguments.swap(0, 1);
        assert!(!prefs.skips_confirmation(&changed.plan(&setup, None).unwrap()));
        changed = second.clone();
        changed.probe.as_mut().unwrap().serial = "456".into();
        assert!(!prefs.skips_confirmation(&changed.plan(&setup, None).unwrap()));
        setup.local.hardware.board = "another-target".into();
        assert!(!prefs.skips_confirmation(&second.plan(&setup, None).unwrap()));
        setup.local.hardware.board.clear();
        setup.local.cores.entry("application".into()).or_default().endpoint = Some("endpoint-b".into());
        assert!(!prefs.skips_confirmation(&second.plan(&setup, None).unwrap()));
        setup.local.cores.clear();
        setup.root.push("other");
        assert!(!prefs.skips_confirmation(&second.plan(&setup, None).unwrap()));
        with_profiles(&mut setup, &profiles[..1]);
        prefs.retain_commands(&setup);
        assert!(prefs.last.is_none() && prefs.approved.is_empty());
    }

    #[test]
    fn flash_ready_keeps_device_scan_as_the_next_debug_step() {
        let root = tempfile::tempdir().unwrap();
        let mut setup = Setup::draft(root.path().to_owned());
        setup.session.cores[0].images[0].elf = "firmware.elf".into();
        std::fs::write(root.path().join("firmware.elf"), b"\x7fELF").unwrap();
        let mut view = DebugWorkspace::new();
        view.live.file_readiness.found = crate::readiness::inspect_files(&setup);
        view.live.setup = Some(setup.clone());
        assert_eq!(view.agent_setup_status()["next_debug_operation"], "probes");

        setup.local.hardware.serial = "123".into();
        with_profiles(&mut setup, &[FlashProfile {
            name: "App".into(), executable: "programmer".into(),
            arguments: vec!["${image:application/app}".into()],
            probe: Some(FlashProbe { kind: "fixture".into(), serial: "123".into() }),
        }]);
        view.live.setup = Some(setup.clone());
        let status = view.agent_setup_status();
        assert_eq!(status["ready_to_flash"], true, "{status}");
        assert_eq!(status["ready_to_debug"], false);
        assert_eq!(status["next_debug_operation"], "scan");
        assert!(status["next"].as_str().unwrap().contains("bkpt_setup scan"));

        setup.local.cores.entry("application".into()).or_default().endpoint = Some("default".into());
        view.live.setup = Some(setup.clone());
        let status = view.agent_setup_status();
        assert_eq!(status["ready_to_debug"], true, "{status}");
        assert!(status["next_debug_operation"].is_null());
        assert_eq!(status["next"], "Setup complete");

        // A programmer's own probe does not select the debugger's probe.
        setup.local.hardware.serial.clear();
        view.live.setup = Some(setup);
        let status = view.agent_setup_status();
        assert_eq!(status["ready_to_flash"], true, "{status}");
        assert_eq!(status["ready_to_debug"], false);
        assert_eq!(status["next_debug_operation"], "probes");
    }

    #[test]
    fn flash_status_names_the_agent_step_for_each_missing_piece() {
        let mut view = DebugWorkspace::new();
        let mut setup = Setup::draft(std::env::temp_dir());
        view.live.setup = Some(setup.clone());
        let missing = view.agent_flash_status();
        assert_eq!(missing["ready"], false);
        assert!(missing["next"].as_str().unwrap().contains("bkpt_setup flash_command"));

        let managed = FlashProfile {
            name: "application".into(),
            executable: "programmer".into(),
            arguments: vec!["${image:application/app}".into(), "${probeSerial}".into()],
            probe: Some(FlashProbe { kind: "fixture".into(), serial: "123".into() }),
        };
        setup.session.cores[0].images[0]
            .extra
            .insert("bkptBuildManaged".into(), true.into());
        assert!(uses_build_managed_image(&setup, &managed));
        with_profiles(&mut setup, std::slice::from_ref(&managed));
        view.live.setup = Some(setup.clone());
        let unprepared = view.agent_flash_status();
        assert_eq!(unprepared["ready"], false);
        assert!(unprepared["commands"][0]["next"].as_str().unwrap().contains("bkpt_setup prepare"));

        let script = FlashProfile { arguments: vec!["${probeSerial}".into()], ..managed };
        assert!(!uses_build_managed_image(&setup, &script));
        with_profiles(&mut setup, std::slice::from_ref(&script));
        view.live.setup = Some(setup);
        let ready = view.agent_flash_status();
        assert_eq!(ready["ready"], true, "{ready}");
        assert_eq!(ready["commands"][0]["next"], "");
    }

    #[gpui::test]
    fn agent_cannot_promote_a_placeholder_or_report_missing_firmware_ready(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        let root = tempfile::tempdir().unwrap();
        let mut setup = Setup::draft(root.path().to_owned());
        let mut command = FlashProfile {
            name: "Application".into(), executable: "programmer".into(),
            arguments: vec!["${image:cpu/application}".into()],
            probe: Some(FlashProbe { kind: "fixture".into(), serial: "123".into() }),
        };
        let view = cx.new(|_| DebugWorkspace::new());
        view.update(cx, |view, cx| {
            view.live.setup = Some(setup.clone());
            for arg in ["${image:cpu/application}", "${image:application/app}"] {
                command.arguments[0] = arg.into();
                let error = view.agent_save_flash_command(command.clone(), cx).unwrap_err();
                assert!(error.contains("prepare") && !error.contains("Configured:"), "{error}");
                assert!(!view.live.saving);
                assert_eq!(view.setup(), Some(&setup));
            }
            with_profiles(&mut setup, &[command.clone()]);
            view.live.setup = Some(setup.clone());
            view.live.file_readiness.found = crate::readiness::inspect_files(&setup);
            assert_eq!(view.agent_setup_status()["ready_to_flash"], false);
            setup.session.cores[0].images[0].elf = "real.elf".into();
            view.live.setup = Some(setup.clone());
            view.live.file_readiness.found = crate::readiness::inspect_files(&setup);
            assert_eq!(view.agent_flash_status()["ready"], false);
            std::fs::write(root.path().join("real.elf"), b"\x7fELF").unwrap();
            view.live.file_readiness.found = crate::readiness::inspect_files(&setup);
            assert_eq!(view.agent_flash_status()["ready"], true);
        });
    }

    #[test]
    fn a_flash_command_names_only_configured_images() {
        let setup = Setup::draft(std::env::temp_dir());
        let mut profile = FlashProfile {
            name: "application".into(),
            executable: "programmer".into(),
            arguments: vec!["--write".into(), "${image:application/app}".into()],
            probe: None,
        };
        assert!(check_image_references(&setup, &profile).is_ok());
        profile.arguments.push("${image:radio/app}".into());
        let error = check_image_references(&setup, &profile).unwrap_err();
        assert!(error.contains("${image:radio/app}") && error.contains("${image:application/app}"), "{error}");
    }
}
