// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{DebugEvent, DebugWorkspace};
use bkpt_debug_model::config::{CoreRole, ImageId};
use bkpt_debug_runtime::{Command, TargetChoice};
use gpui::*;

/// The probe an unattended caller may select from those attached now.
#[derive(Debug, PartialEq)]
pub struct ProbeChoice {
    pub serial: String,
    /// Several probes of this kind are attached, so the engineer confirms the
    /// serial: flashing later runs without a preview.
    pub engineer_confirms: bool,
}

/// One attached probe of the kind may be taken without asking. With several,
/// the caller must name a serial, and never guesses one. `complete` says the
/// list comes from a listing of that kind that succeeded and was not cut short
/// during this call: any other list can hide a second probe, so it never
/// proves there is only one, and a named serial in it is confirmed instead.
pub fn choose_probe(kind: &str, attached: &[&str], requested: Option<&str>, complete: bool) -> Result<ProbeChoice, String> {
    let listed = || attached.join(", ");
    let requested = requested.map(str::trim).filter(|serial| !serial.is_empty());
    if !complete {
        return match requested {
            Some(serial) if attached.contains(&serial) => Ok(ProbeChoice { serial: serial.to_owned(), engineer_confirms: true }),
            Some(serial) => Err(format!(
                "Studio could not list every attached {kind} probe, and the last list does not include {serial}. Run probes again once nothing else uses them"
            )),
            None => Err(format!(
                "Studio could not list every attached {kind} probe, so it cannot tell whether only one is attached. Ask the engineer for the serial, then run select_probe with it"
            )),
        };
    }
    match (requested, attached) {
        (_, []) => Err(format!(
            "No {kind} probe is attached. Connect the board's debug probe, then run probes again"
        )),
        (None, [only]) => Ok(ProbeChoice { serial: (*only).to_owned(), engineer_confirms: false }),
        (None, _) => Err(format!(
            "Several {kind} probes are attached ({}). Do not guess: ask the engineer which serial is connected to this board, then run select_probe with that serial",
            listed()
        )),
        (Some(serial), _) if !attached.contains(&serial) => Err(format!(
            "No attached {kind} probe has serial {serial}. Attached {kind} probes: {}",
            listed()
        )),
        (Some(serial), _) => Ok(ProbeChoice { serial: serial.to_owned(), engineer_confirms: attached.len() > 1 }),
    }
}

/// The supported architecture to debug `kind` with: the requested one, the
/// current one when it supports the probe, or the only one that does.
pub fn architecture_for_probe<'a>(known: &'a [TargetChoice], current: &str, kind: &str, requested: Option<&str>) -> Result<&'a str, String> {
    let supported: Vec<&str> = known
        .iter()
        .filter(|choice| choice.probe_kind == kind)
        .map(|choice| choice.architecture.as_str())
        .collect();
    let choices = || {
        known
            .iter()
            .map(|choice| format!("{} with {}", choice.architecture, choice.probe_kind))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if let Some(requested) = requested.map(str::trim).filter(|value| !value.is_empty()) {
        return supported
            .iter()
            .find(|architecture| **architecture == requested)
            .copied()
            .ok_or_else(|| format!("Studio does not debug {requested} with a {kind} probe. Supported: {}", choices()));
    }
    match supported.as_slice() {
        [] => Err(format!("Studio does not debug with a {kind} probe. Supported: {}", choices())),
        [only] => Ok(*only),
        several => several
            .iter()
            .find(|architecture| **architecture == current)
            .copied()
            .ok_or_else(|| format!(
                "A {kind} probe debugs several architectures ({}). Name the architecture",
                several.join(", ")
            )),
    }
}

impl DebugWorkspace {
    /// No save, discovery or file check is in flight, so the setup an agent
    /// reads is the one Setup shows.
    pub fn setup_settled(&self) -> bool {
        !self.live.saving && self.live.snapshot.busy.is_none() && !self.live.file_readiness.pending
    }

    /// Changes whenever the project's setup is replaced, as by a reload.
    pub fn setup_generation(&self) -> u64 {
        self.live.generation
    }

    /// What `setup_settled` still waits for, in words.
    pub fn setup_pending(&self) -> Vec<String> {
        let mut pending = Vec::new();
        if self.live.saving {
            pending.push("a Setup save".to_owned());
        }
        if let Some(busy) = &self.live.snapshot.busy {
            pending.push(busy.clone());
        }
        if self.live.file_readiness.pending {
            pending.push("the Toolkit and ELF file checks".to_owned());
        }
        pending
    }

    /// Sends the setup's own configuration to the engine again, after a
    /// listing for another target that was not selected.
    pub fn restore_discovery_configuration(&mut self, cx: &mut Context<Self>) {
        if let Some(setup) = self.discovery_setup() {
            self.command(Command::UpdateConfiguration(setup), cx);
        }
    }

    /// Changes when a probe listing or other discovery action finishes, or fails.
    pub fn discovery_marker(&self) -> (u64, u64) {
        (self.live.snapshot.completed_actions, self.live.snapshot.error_revision)
    }

    /// Setup's Refresh probes, refused instead of interrupting other work.
    pub fn refresh_probes(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if self.recordings.active() {
            return Err("Close the recording in Studio before listing probes".into());
        }
        if self.live.flash_cancel.is_some() {
            return Err("A flash command is running".into());
        }
        if self.live.snapshot.connection.is_some() {
            return Err("A debug session is connected; the list shows the probes found before it started".into());
        }
        if self.live.editing {
            return Err("The engineer is editing the target configuration in Setup".into());
        }
        let setup = self.live.setup.as_ref().ok_or("Open the project in Setup first")?;
        if setup.uses_simulator() {
            return Err("The project targets a simulator, which lists no probes. Run select_probe with probe_kind to target hardware".into());
        }
        self.target_action("discover", cx)
    }

    /// Why the project's settings must not be reloaded from disk now. A reload
    /// replaces the setup, which ends the session, closes a recording or replay
    /// and drops open drafts, so as with a saved app setting the change waits
    /// until this work is finished.
    pub fn reload_blocker(&self, cx: &App) -> Option<String> {
        let mut reasons = Vec::new();
        if self.live.snapshot.connection.is_some() {
            reasons.push("a debug session is connected");
        } else if self.live.snapshot.debug_probe_reserved {
            reasons.push("the debugger still holds the probe after a failed operation");
        }
        if self.recordings.active() {
            reasons.push("a recording or replay is open");
        }
        if self.live.flash_cancel.is_some() {
            reasons.push("a flash command is running");
        }
        if self.live.editing {
            reasons.push("the engineer has unsaved target or firmware edits open in Setup");
        }
        if self.live.flash_editor.is_some() {
            reasons.push("save or cancel the flash command edit in Tools");
        }
        if self.simulators_view.as_ref().is_some_and(|view| view.read(cx).has_unsaved_edits()) {
            reasons.push("save or cancel the simulator edit in Tools");
        }
        if self.app_settings.as_ref().is_some_and(|settings| settings.read(cx).has_unsaved_edits(cx)) {
            reasons.push("the engineer has unsaved edits in Setup > Tools");
        }
        (!reasons.is_empty()).then(|| reasons.join(", "))
    }

    /// The build the next flash or debug launch uses, if the engineer kept one.
    pub fn prepared_build(&self) -> Option<&bkpt_debug_runtime::launch::LaunchArtifacts> {
        self.live.next_launch.as_ref()
    }

    /// The serials of attached `kind` probes, from a listing that finished
    /// after `since` (a `discovery_marker`), and whether that listing is
    /// complete for the kind: it reported no error, was not cut short, and
    /// every source of the kind answered.
    pub fn listed_since(&self, kind: &str, since: (u64, u64)) -> (Vec<String>, bool) {
        let snapshot = &self.live.snapshot;
        let complete = snapshot.completed_actions != since.0
            && snapshot.error_revision == since.1
            && !snapshot.probes_truncated
            && !snapshot.probe_sources_unavailable.iter().any(|source| source.kind == kind);
        (self.attached_serials(kind), complete)
    }

    /// Setup's Refresh probes for the target `target` names, which is the
    /// current one when `None`. Another target is listed through a copy of
    /// the setup that is never saved, so nothing changes until a selection is
    /// approved.
    pub fn refresh_probes_as(&mut self, target: Option<(&str, &str)>, cx: &mut Context<Self>) -> Result<(), String> {
        let Some((architecture, kind)) = target else {
            return self.refresh_probes(cx);
        };
        if self.recordings.active() {
            return Err("Close the recording in Studio before listing probes".into());
        }
        if self.live.flash_cancel.is_some() {
            return Err("A flash command is running".into());
        }
        if self.live.snapshot.connection.is_some() {
            return Err("A debug session is connected; the list shows the probes found before it started".into());
        }
        if self.live.snapshot.busy.is_some() || self.live.saving {
            return Err("Studio is busy with another Setup operation; run this again when it finishes".into());
        }
        if self.live.editing {
            return Err("The engineer is editing the target configuration in Setup".into());
        }
        let mut setup = self.discovery_setup().ok_or("Open the project in Setup first")?;
        setup.select_target(architecture, kind)?;
        self.refresh_readiness(cx);
        self.command(Command::Discover(setup), cx);
        cx.notify();
        Ok(())
    }

    /// The agent's select_probe, applied and saved once after it was approved:
    /// the architecture and probe kind (as Setup's target menu sets them), the
    /// probe serial and, when given, the device. Refused while the engineer has
    /// a target or firmware draft open, which a selection would discard.
    pub fn agent_select_target(
        &mut self,
        architecture: &str,
        kind: &str,
        serial: &str,
        device: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.recordings.active() || self.live.snapshot.connection.is_some() || self.live.snapshot.busy.is_some() || self.live.saving {
            return Err("Disconnect or wait before selecting another probe".into());
        }
        if self.live.editing {
            return Err("The engineer has unsaved target or firmware edits open in Setup. Ask them to save or cancel that edit, then run select_probe again".into());
        }
        if !self.live.snapshot.probes.iter().any(|probe| probe.kind == kind && probe.serial == serial) {
            return Err("That probe is not in the discovery results. Run probes again".into());
        }
        let mut setup = self.live.setup.clone().ok_or("Open the project in Setup first")?;
        let hardware = &setup.local.hardware;
        let target_changed = setup.target_architecture() != architecture || hardware.probe_kind != kind || setup.uses_simulator();
        // Save an explicit architecture even when a legacy empty value
        // already means Cortex-M. That alone does not change the CPU.
        if target_changed || hardware.architecture.is_empty() {
            setup.select_target(architecture, kind)?;
        }
        if !setup.uses_jlink_library() && (target_changed || setup.local.hardware.serial != serial) {
            for binding in setup.local.cores.values_mut() {
                binding.endpoint = None;
                binding.cpuid = None;
            }
        }
        setup.local.hardware.serial = serial.into();
        if let Some(device) = device {
            setup.local.hardware.device = device.trim().into();
        }
        setup.bind_default_endpoint();
        if self.live.setup.as_ref() == Some(&setup) {
            return Ok(());
        }
        if target_changed {
            self.live.snapshot.discovered_setup = None;
            self.live.snapshot.target_capabilities = None;
            self.live.snapshot.architecture = None;
            self.live.simulator_providers_requested = false;
        }
        self.live.snapshot.scan = None;
        self.live.applied_scan = None;
        self.live.snapshot.error = None;
        // A different SEGGER device can select another CPU. Keep the current
        // launch target until the save checks all roles, including inactive ones.
        if !setup.uses_jlink_library() || (setup.session.cores.len() == 1 && !setup.local.has_inactive_cores) {
            self.live.setup = Some(setup.clone());
        }
        self.live.saving = true;
        cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
        cx.notify();
        Ok(())
    }

    /// The probes Setup's scan found, as Setup > Probe lists them.
    pub fn agent_probes(&self) -> serde_json::Value {
        let setup = self.live.setup.as_ref();
        let hardware = setup.map(|setup| &setup.local.hardware);
        let snapshot = &self.live.snapshot;
        serde_json::json!({
            "probes": snapshot.probes.iter().map(|probe| serde_json::json!({
                "probe_kind": probe.kind, "serial": probe.serial, "version": probe.version,
                "vid": probe.vid, "pid": probe.pid,
                "selected": hardware.is_some_and(|hardware| hardware.probe_kind == probe.kind && hardware.serial == probe.serial),
            })).collect::<Vec<_>>(),
            "possibly_incomplete": snapshot.probes_truncated,
            "unavailable": snapshot.probe_sources_unavailable.iter()
                .map(|source| serde_json::json!({"probe_kind": source.kind, "reason": source.reason}))
                .collect::<Vec<_>>(),
            "target": hardware.map(|hardware| serde_json::json!({
                "architecture": hardware.architecture, "probe_kind": hardware.probe_kind,
                "serial": hardware.serial, "device": hardware.device,
                "simulated": setup.is_some_and(|setup| setup.uses_simulator()),
            })),
            "supported": self.target_choices().iter().map(|choice| serde_json::json!({
                "architecture": choice.architecture, "probe_kind": choice.probe_kind, "label": choice.label,
            })).collect::<Vec<_>>(),
        })
    }

    /// The targets that can be chosen, as Setup's menu offers them.
    pub fn target_choices(&self) -> Vec<TargetChoice> {
        self.live.setup.as_ref().map(|setup| setup.target_choices()).unwrap_or_default()
    }

    /// The serials of attached probes of `kind`, from the latest listing.
    pub fn attached_serials(&self, kind: &str) -> Vec<String> {
        self.live.snapshot.probes.iter().filter(|probe| probe.kind == kind).map(|probe| probe.serial.clone()).collect()
    }

    /// The target's architecture and probe kind as Setup saved them.
    pub fn selected_target(&self) -> Option<(String, String, String)> {
        let setup = self.live.setup.as_ref()?;
        let hardware = &setup.local.hardware;
        Some((setup.target_architecture().to_owned(), hardware.probe_kind.clone(), hardware.serial.clone()))
    }

    pub(crate) fn target_scan_blocker(&self) -> Option<String> {
        if self.live.flash_cancel.is_some() { return Some("Wait for Flash to finish".into()); }
        if self.recordings.active() { return Some("Close the recording before scanning a live target.".into()); }
        let Some(setup) = &self.live.setup else { return Some("Open a project and configure its target first.".into()); };
        if let Some(reason) = setup.target_scan_unavailable() {
            return Some(reason.into());
        }
        if self.live.snapshot.connection.is_some() { return Some("End the debug session before scanning the target.".into()); }
        if let Some(busy) = &self.live.snapshot.busy { return Some(format!("Wait for the current operation: {busy}.")); }
        if self.live.saving { return Some("Wait for the target configuration to finish saving.".into()); }
        if self.live.editing { return Some("Save your target configuration or Cancel before scanning.".into()); }
        if setup.local.hardware.serial.trim().is_empty() { return Some("Select a probe before scanning the target.".into()); }
        None
    }

    pub fn configured_launch(&self) -> Result<bkpt_debug_runtime::config::Setup, String> {
        if let Some(reason) = self.session_blocker() { return Err(reason); }
        self.next_launch_setup()?.for_core(self.live.single_core.as_ref())
    }

    pub(crate) fn session_blocker(&self) -> Option<String> {
        if self.live.flash_cancel.is_some() { return Some("Wait for Flash to finish".into()); }
        if self.live.snapshot.connection.is_some() {
            return Some("End the current session first".into());
        }
        if let Some(busy) = &self.live.snapshot.busy {
            return Some(format!("Busy: {busy}"));
        }
        if self.live.saving || self.live.editing {
            return Some("Save your target configuration or Cancel first".into());
        }
        let setup = match self.next_launch_setup() {
            Ok(setup) => setup, Err(error) => return Some(error),
        };
        // Readiness is judged on what will be launched: the projection binds a
        // single-endpoint target's one core, which the full project does not.
        let projected = match setup.for_core(self.live.single_core.as_ref()) {
            Ok(projected) => projected, Err(error) => return Some(error),
        };
        let checks = crate::readiness::checks(&projected, &self.live.snapshot, self.live.single_core.as_ref(), &self.live.file_readiness);
        crate::readiness::blocker(&checks).map(|check| format!("{}: {}", check.label, check.hint))
    }

    pub(crate) fn save_target_configuration(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if self.recordings.active() { return Err("Close the recording before saving target configuration".into()); }
        if self.live.saving { return Err("Target configuration is still saving".into()); }
        let form = self.live.form.as_ref().ok_or("Open Edit firmware & peripherals first")?;
        let setup = form.read(cx).draft(cx)?;
        self.live.saving = true;
        cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
        cx.notify();
        Ok(())
    }

    pub fn select_probe(
        &mut self,
        kind: &str,
        serial: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.recordings.active() || self.live.snapshot.connection.is_some() || self.live.snapshot.busy.is_some() || self.live.saving {
            return Err("Disconnect or wait before selecting another probe".into());
        }
        if !self
            .live
            .snapshot
            .probes
            .iter()
            .any(|p| p.kind == kind && p.serial == serial)
        {
            return Err("That probe is not in the discovery results. Refresh probes".into());
        }
        let setup = self.live.setup.as_mut().ok_or("Open a project first")?;
        if setup.local.hardware.serial == serial && setup.local.hardware.probe_kind == kind {
            return Ok(());
        }
        if kind != setup.local.hardware.probe_kind {
            return Err("Choose the matching architecture and probe in Setup first".into());
        }
        if !setup.uses_jlink_library() {
            for binding in setup.local.cores.values_mut() {
                binding.endpoint = None;
                binding.cpuid = None;
            }
        }
        setup.local.hardware.probe_kind = kind.into();
        setup.local.hardware.serial = serial.into();
        setup.bind_default_endpoint();
        self.live.snapshot.scan = None;
        self.live.applied_scan = None;
        self.live.form = None;
        self.live.snapshot.error = None;
        self.live.saving = true;
        cx.emit(DebugEvent::SaveSetup(Box::new(setup.clone())));
        cx.notify();
        Ok(())
    }
    pub fn target_action(&mut self, action: &str, cx: &mut Context<Self>) -> Result<(), String> {
        if self.recordings.active() { return Err("Leave Recorded mode before changing the target session".into()); }
        if action == "connect" {
            if let Some(reason) = self.target_scan_blocker() { return Err(reason); }
        }
        let mut setup = self.live.setup.clone().ok_or("Open a project first")?;
        setup.bind_default_endpoint();
        if matches!(action, "discover" | "connect") { self.refresh_readiness(cx); }
        match action {
            "configure" => {
                if self.live.snapshot.connection.is_some() || self.live.snapshot.busy.is_some() {
                    return Err("Disconnect or wait before editing the target".into());
                }
                self.live.editing = true;
            }
            "back" => {
                self.live.editing = false;
                self.live.form = None;
                // App settings saved during the edit were held back; nothing else
                // need publish a snapshot before the next Start, so apply them here.
                self.apply_app_settings(cx);
            }
            "discover" => self.command(Command::Discover(self.discovery_setup().unwrap_or(setup)), cx),
            "connect" => self.command(Command::Scan(self.discovery_setup().unwrap_or(setup)), cx),
            "start" | "attach" | "attach-halted" => {
                let launch = self.configured_launch()?;
                let mode = match action {
                    "start" => bkpt_debug_runtime::SessionMode::Start,
                    "attach" => bkpt_debug_runtime::SessionMode::Attach,
                    _ => bkpt_debug_runtime::SessionMode::AttachHalted,
                };
                self.command(
                    Command::Open {
                        setup: launch,
                        mode,
                    },
                    cx,
                );
                self.live.saving = true;
                // Persist launch choices without starting discovery while Open is in flight.
                self.live.session_saving = true;
                cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
            }
            "disconnect" => self.command(Command::Disconnect, cx),
            "refresh" => self.command(Command::RefreshStatus, cx),
            _ => return Err("Unknown Setup action".into()),
        }
        cx.notify();
        Ok(())
    }
    pub fn set_image_path(
        &mut self,
        role: CoreRole,
        image: ImageId,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.recordings.active() || self.live.snapshot.connection.is_some() || self.live.snapshot.busy.is_some() || self.live.saving {
            return Err("Disconnect or wait before changing firmware".into());
        }
        let mut setup = self.live.setup.clone().ok_or("Open a project first")?;
        if !setup
            .session
            .core(&role)
            .is_some_and(|c| c.images.iter().any(|i| i.id == image))
        {
            return Err("Unknown core or image".into());
        }
        let value = path
            .strip_prefix(&setup.root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        if let Some(firmware) = setup.session.cores.iter_mut().find(|core| core.role == role).and_then(|core| core.images.iter_mut().find(|firmware| firmware.id == image)) {
            firmware.extra.remove("bkptBuildManaged");
            firmware.extra.insert("bkptManualWithBuild".into(), true.into());
        }
        setup
            .local
            .cores
            .entry(role.clone())
            .or_default()
            .image_paths
            .insert(image.clone(), value);
        let launch = self.remaining_build_for_image(&role, &image);
        self.save_firmware_choice(setup, launch, self.live.single_core.clone(), cx)
    }
    pub(crate) fn clear_image_path(&mut self, role: &CoreRole, image: &ImageId, cx: &mut Context<Self>) -> Result<(), String> {
        let mut setup = self.live.setup.clone().ok_or("Open a project first")?;
        crate::setup_form::clear_firmware(&mut setup, role, image)?;
        let launch = self.remaining_build_for_image(role, image);
        self.save_firmware_choice(setup, launch, self.live.single_core.clone(), cx)
    }

    fn remaining_build_for_image(&self, role: &CoreRole, image: &ImageId) -> Option<bkpt_debug_runtime::launch::LaunchArtifacts> {
        let setup = self.live.setup.as_ref()?;
        self.live.next_launch.as_ref().filter(|build| build.source().images().iter().any(|built| {
            (&built.target.core_role != role || &built.target.image_id != image)
                && setup.session.core(&built.target.core_role).is_some_and(|core| core.images.iter().any(|other|
                    other.id == built.target.image_id && other.extra.get("bkptManualWithBuild").and_then(serde_json::Value::as_bool) != Some(true)))
        })).cloned()
    }

    pub(crate) fn choose_elf(&mut self, role: CoreRole, image: ImageId, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose firmware ELF".into()),
        });
        let generation = self.live.generation;
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        if this.live.generation == generation {
                            if let Err(reason) = this.set_image_path(role, image, path, cx) {
                                this.live.snapshot.record_error(reason);
                            }
                        }
                    });
                }
            }
        })
        .detach();
    }
    pub fn targets_editing(&self) -> bool {
        self.live.editing
    }
}

#[cfg(test)]
mod tests {
    use crate::DebugWorkspace;
    use bkpt_debug_runtime::{config::Setup, Phase};

    #[test]
    fn scan_gate_explains_disconnected_blockers_and_riscv_attach_discovery() {
        let mut view = DebugWorkspace::new();
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.local.hardware.architecture = "cortex-m".into();
        setup.local.hardware.serial = "test-probe".into();
        view.live.setup = Some(setup);
        assert!(view.target_scan_blocker().is_none());
        view.live.editing = true;
        assert!(view.target_scan_blocker().unwrap().contains("Save your target configuration"));
        view.live.editing = false;
        view.live.saving = true;
        assert!(view.target_scan_blocker().unwrap().contains("finish saving"));
        view.live.saving = false;
        view.live.snapshot.busy = Some("Reading probes".into());
        assert!(view.target_scan_blocker().unwrap().contains("Reading probes"));
        view.live.snapshot.busy = None;
        view.live.setup.as_mut().unwrap().local.hardware.architecture = "riscv".into();
        assert!(view.target_scan_blocker().unwrap().contains("Attach or Start"));
    }

    #[test]
    fn an_unattended_probe_choice_takes_only_a_single_attached_probe() {
        use super::{ProbeChoice, choose_probe};
        let none = choose_probe("kind-a", &[], None, true).unwrap_err();
        assert!(none.starts_with("No kind-a probe is attached"), "{none}");
        assert!(choose_probe("kind-a", &[], Some("123"), true).is_err());
        assert_eq!(
            choose_probe("kind-a", &["123"], None, true).unwrap(),
            ProbeChoice { serial: "123".into(), engineer_confirms: false }
        );
        assert_eq!(
            choose_probe("kind-a", &["123"], Some(" 123 "), true).unwrap(),
            ProbeChoice { serial: "123".into(), engineer_confirms: false }
        );
        let several = choose_probe("kind-a", &["123", "456"], None, true).unwrap_err();
        assert!(several.contains("Do not guess") && several.contains("123, 456"), "{several}");
        assert!(choose_probe("kind-a", &["123", "456"], Some("  "), true).is_err());
        assert_eq!(
            choose_probe("kind-a", &["123", "456"], Some("456"), true).unwrap(),
            ProbeChoice { serial: "456".into(), engineer_confirms: true }
        );
        let unknown = choose_probe("kind-a", &["123", "456"], Some("789"), true).unwrap_err();
        assert!(unknown.contains("789") && unknown.contains("123, 456"), "{unknown}");
    }

    #[test]
    fn a_failed_or_cut_short_probe_listing_never_proves_a_single_probe() {
        use super::{ProbeChoice, choose_probe};
        // A cached "123" after a listing that failed or was truncated with a second probe attached.
        let guessed = choose_probe("kind-a", &["123"], None, false).unwrap_err();
        assert!(guessed.contains("Ask the engineer"), "{guessed}");
        assert_eq!(
            choose_probe("kind-a", &["123"], Some("123"), false).unwrap(),
            ProbeChoice { serial: "123".into(), engineer_confirms: true },
            "a named serial is confirmed by the engineer"
        );
        assert!(choose_probe("kind-a", &["123"], Some("456"), false).is_err());
        assert!(choose_probe("kind-a", &[], None, false).is_err());
    }

    #[test]
    fn a_probe_kind_selects_a_supported_architecture_from_the_catalog() {
        use super::architecture_for_probe;
        use bkpt_debug_runtime::TARGET_CHOICES;
        let known = Setup::draft(std::env::temp_dir()).target_choices();
        for (architecture, probe, _) in TARGET_CHOICES {
            let offered = TARGET_CHOICES.iter().filter(|(_, other, _)| other == probe).count();
            assert_eq!(architecture_for_probe(&known, architecture, probe, None).unwrap(), *architecture);
            assert_eq!(architecture_for_probe(&known, "", probe, Some(*architecture)).unwrap(), *architecture);
            if offered == 1 {
                assert_eq!(architecture_for_probe(&known, "", probe, None).unwrap(), *architecture);
            }
        }
        assert!(architecture_for_probe(&known, "", "no-such-probe", None).unwrap_err().contains("Supported"));
        let (_, probe, _) = TARGET_CHOICES[0];
        assert!(architecture_for_probe(&known, "", probe, Some("no-such-architecture")).is_err());
    }

    fn probe(kind: &str, serial: &str) -> bkpt_debug_runtime::Snapshot {
        let mut snapshot = bkpt_debug_runtime::Snapshot::default();
        snapshot.probes = vec![serde_json::from_value(serde_json::json!({
            "kind": kind, "serial": serial, "version": "", "vid": null, "pid": null,
        })).unwrap()];
        snapshot
    }

    #[gpui::test]
    fn jlink_device_or_serial_edit_preserves_explicit_cpu_constraints(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        let view = cx.new(|_| DebugWorkspace::new());
        view.update(cx, |view, cx| {
            let mut setup = Setup::draft(std::env::temp_dir());
            setup.local.hardware.architecture.clear();
            setup.local.hardware.probe_kind = "jlink".into();
            setup.local.hardware.serial = "123456".into();
            setup.local.hardware.speed_khz = Some(8000);
            let core = setup.local.cores.entry("application".into()).or_default();
            core.endpoint = Some("ap1:0xe000e000".into());
            core.cpuid = Some(0x410fc241);
            let expected = setup.local.cores.clone();
            view.live.setup = Some(setup);
            for serial in ["123456", "234567"] {
                view.live.saving = false;
                view.live.snapshot = probe("jlink", serial);
                view.agent_select_target("cortex-m", "jlink", serial, Some("PART-1"), cx).unwrap();
                let setup = view.live.setup.as_ref().unwrap();
                assert_eq!(setup.local.cores, expected);
                assert_eq!(setup.local.hardware.architecture, "cortex-m");
                assert_eq!(setup.local.hardware.speed_khz, Some(8000));
                assert!(setup.attach_config().unwrap_err().contains("explicit endpoint"));
            }
        });
    }

    #[gpui::test]
    fn rejected_agent_retarget_keeps_the_previous_jlink_device(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        let view = cx.new(|_| DebugWorkspace::new());
        view.update(cx, |view, cx| {
            let mut setup = Setup::draft(std::env::temp_dir());
            setup.select_target("cortex-m", "jlink").unwrap();
            setup.local.hardware.serial = "123456".into();
            setup.local.hardware.device = "first-device".into();
            let mut second = setup.session.cores[0].clone();
            second.role = "second".into();
            setup.session.cores.push(second);
            view.live.setup = Some(setup.clone());
            view.live.snapshot = probe("jlink", "123456");
            view.agent_select_target("cortex-m", "jlink", "123456", Some("other-device"), cx).unwrap();
            view.saved(Err("CPU reassignment required".into()), cx);
            assert_eq!(view.live.setup.as_ref(), Some(&setup));
        });
    }

    #[gpui::test]
    fn a_reload_waits_for_a_session_flash_or_open_draft(cx: &mut gpui::TestAppContext) {
        use bkpt_debug_model::{CoreState, DebugSession, RunState};
        use gpui::AppContext;
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let setup = Setup::draft(std::env::temp_dir());
            let mut model = DebugSession::new(setup.session.clone()).unwrap();
            model.connect("session".into(), 0, vec![CoreState {
                role: "application".into(), endpoint: "application".into(), state: RunState::Halted,
                state_revision: 1, stop_id: 1, source_revision: 1,
                artifacts: [("app".into(), "build".into())].into(), capabilities: Default::default(),
            }]).unwrap();
            workspace.live.setup = Some(setup);
            assert_eq!(workspace.reload_blocker(cx), None);
            workspace.live.snapshot.connection = model.connection().cloned();
            assert!(workspace.reload_blocker(cx).unwrap().contains("debug session"));
            workspace.live.snapshot.connection = None;
            workspace.set_flash_cancel(Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))), cx);
            assert!(workspace.reload_blocker(cx).unwrap().contains("flash command"));
            workspace.set_flash_cancel(None, cx);
            workspace.live.editing = true;
            assert!(workspace.reload_blocker(cx).unwrap().contains("unsaved target or firmware edits"));
        });
    }

    #[gpui::test]
    fn an_agent_selection_keeps_an_open_draft_and_saves_once(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        let workspace = cx.new(|_| DebugWorkspace::new());
        let saves = std::rc::Rc::new(std::cell::Cell::new(0));
        cx.update(|cx| {
            let saves = saves.clone();
            cx.subscribe(&workspace, move |_, event: &crate::DebugEvent, _| {
                if matches!(event, crate::DebugEvent::SaveSetup(_)) {
                    saves.set(saves.get() + 1);
                }
            })
            .detach();
        });
        workspace.update(cx, |workspace, cx| {
            let mut setup = Setup::draft(std::env::temp_dir());
            setup.local.hardware.architecture = "cortex-m".into();
            setup.local.hardware.probe_kind = "stlink".into();
            workspace.live.setup = Some(setup.clone());
            workspace.live.snapshot = probe("jlink", "12345");
            workspace.live.editing = true;
            let refused = workspace.agent_select_target("cortex-m", "jlink", "12345", Some("PART-1"), cx).unwrap_err();
            assert!(refused.contains("unsaved"), "{refused}");
            assert_eq!(workspace.live.setup.as_ref(), Some(&setup), "nothing changed");
            assert!(workspace.live.editing, "the draft stays open");
            workspace.live.editing = false;
            workspace.agent_select_target("cortex-m", "jlink", "12345", Some(" PART-1 "), cx).unwrap();
            let hardware = &workspace.live.setup.as_ref().unwrap().local.hardware;
            assert_eq!((hardware.probe_kind.as_str(), hardware.serial.as_str(), hardware.device.as_str()), ("jlink", "12345", "PART-1"));
            let saved = workspace.live.setup.as_ref().unwrap();
            assert_eq!(saved.local.cores[&"application".into()].endpoint.as_deref(), Some("default"));
            assert!(workspace.target_action("connect", cx).unwrap_err().contains("saving"));
            workspace.live.saving = false;
            assert_eq!(workspace.target_scan_blocker(), None);
        });
        assert_eq!(saves.get(), 1, "the target, probe and device are saved once");
    }

    // Setup builds its form as soon as a project is shown, so the form alone
    // is not a draft: only Edit opens one.
    #[gpui::test]
    fn the_idle_setup_form_does_not_block_the_agent(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        cx.update(gpui_component::init);
        let workspace = cx.new(|_| DebugWorkspace::new());
        let window = cx.add_window(|_, _| gpui::Empty);
        cx.update_window(window.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let mut setup = Setup::draft(std::env::temp_dir());
                setup.local.hardware.probe_kind = "stlink".into();
                workspace.live.setup = Some(setup.clone());
                workspace.live.snapshot = probe("stlink", "S-1");
                workspace.live.form = Some(cx.new(|cx| crate::setup_form::SetupForm::new(setup, window, cx)));
                assert_eq!(workspace.reload_blocker(cx), None);
                workspace.agent_select_target("cortex-m", "stlink", "S-1", None, cx).unwrap();
                let hardware = &workspace.live.setup.as_ref().unwrap().local.hardware;
                assert_eq!((hardware.architecture.as_str(), hardware.serial.as_str()), ("cortex-m", "S-1"));
            });
        })
        .unwrap();
    }

    #[gpui::test]
    fn risc_scan_cannot_silently_refresh_probes(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext;
        let workspace = cx.new(|_| DebugWorkspace::new());
        workspace.update(cx, |workspace, cx| {
            let mut setup = Setup::draft(std::env::temp_dir());
            setup.local.hardware.architecture = "riscv".into();
            workspace.live.setup = Some(setup);
            assert!(workspace.target_action("connect", cx).unwrap_err().contains("separate target scan"));
            assert!(workspace.live.runtime.is_none());
        });
    }

    #[test]
    fn session_gate_requires_saved_valid_configuration_but_allows_retry() {
        let mut view = DebugWorkspace::new();
        assert!(view.session_blocker().unwrap().contains("Open a project"));
        let executable = std::env::current_exe().unwrap();
        let mut setup = Setup::draft(std::env::temp_dir());
        setup.app_toolkit = Some(executable.clone());
        let binding = setup.local.cores.entry("application".into()).or_default();
        binding.endpoint = Some("ap0:0xe000e000".into());
        binding.cpuid = Some(0x410fc241);
        binding.image_paths.insert("app".into(), executable.to_string_lossy().into_owned());
        view.live.file_readiness.found = crate::readiness::inspect_files(&setup);
        view.live.setup = Some(setup);
        assert!(view.session_blocker().is_none());
        view.live.editing = true;
        assert!(view.session_blocker().unwrap().contains("Save"));
        view.live.editing = false;
        view.live.saving = true;
        assert!(view.session_blocker().unwrap().contains("Save"));
        view.live.saving = false;
        view.live.snapshot.busy = Some("Scanning".into());
        assert!(view.session_blocker().unwrap().contains("Scanning"));
        view.live.snapshot.busy = None;
        view.live.snapshot.phase = Phase::Failed;
        assert!(view.session_blocker().is_none());
        view.live.setup.as_mut().unwrap().local.cores.get_mut(&"application".into()).unwrap().endpoint = None;
        assert!(view.session_blocker().unwrap().contains("CPU selection"));
    }
}
