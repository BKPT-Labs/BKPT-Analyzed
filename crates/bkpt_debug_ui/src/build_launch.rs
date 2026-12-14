// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{DebugEvent, DebugWorkspace};
use bkpt_debug_runtime::{config::Setup, launch::LaunchArtifacts};
use gpui::*;

use bkpt_debug_model::config::{CoreRole, ImageTarget};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(crate) struct FirmwareUndo {
    previous: Setup,
    pub(super) applied: Setup,
    reuse: BTreeMap<CoreRole, ImageTarget>,
    launch: Option<LaunchArtifacts>,
    role: Option<CoreRole>,
}

pub(crate) struct FirmwareSave {
    expected: Setup,
    pub reuse: BTreeMap<CoreRole, ImageTarget>,
    pub launch: Option<LaunchArtifacts>,
    pub role: Option<CoreRole>,
    pub undo: Option<FirmwareUndo>,
}

fn matches_saved_firmware(setup: &Setup, artifacts: &LaunchArtifacts) -> bool {
    setup.session.cores.iter().all(|core| core.images.iter().all(|image| {
        match artifacts.selected_image(&core.role, image) {
            Ok(Some(built)) => {
                if bkpt_debug_runtime::launch::follows_build(image)
                    && image.elf == format!("bkpt-build:{}/{}", core.role.0, image.id.0) {
                    return true;
                }
                let path = setup.local.cores.get(&core.role)
                    .and_then(|binding| binding.image_paths.get(&image.id)).unwrap_or(&image.elf);
                let saved = bkpt_debug_runtime::launch::tool_path(&setup.root.join(path));
                let output = bkpt_debug_runtime::launch::tool_path(&built.source_path);
                std::path::Path::new(&saved) == std::path::Path::new(&output)
            }
            Ok(None) => image.extra.get("bkptManualWithBuild").and_then(serde_json::Value::as_bool) == Some(true),
            Err(_) => false,
        }
    }))
}

impl DebugWorkspace {
    /// Build completions belong to the live project even while inspectors show a recording.
    fn build_project(&self) -> Option<&Setup> {
        self.recordings.original_setup.as_ref().map_or(self.live.setup.as_ref(), Option::as_ref)
    }

    /// Only the next launch changes. A running session keeps its own image set.
    pub fn invalidate_build(&mut self, root: &std::path::Path, cx: &mut Context<Self>) {
        if self.build_project().is_none_or(|setup|
            !bkpt_debug_runtime::launch::same_project_root(root, &setup.root)) {
            return;
        }
        self.recordings.pending_build = None;
        self.live.available_build = None;
        self.live.build_core_reuse.clear();
        self.live.firmware_undo = None;
        if let Some(change) = &mut self.live.firmware_save {
            change.launch = None;
            change.undo = None;
        }
        if self.live.next_launch.take().is_some() && !self.recordings.active() {
            self.refresh_readiness(cx);
            cx.notify();
        }
    }

    /// Mirror the projection used on disk without writing a second copy or
    /// reloading the device, and preserve the base of concurrent debug edits.
    pub fn sync_project_firmware(
        &mut self, previous: &Setup, saved: &Setup, cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(current) = self.build_project().filter(|setup|
            bkpt_debug_runtime::launch::same_project_root(&saved.root, &setup.root)) else { return Ok(()) };
        if current.session == saved.session && current.local == saved.local { return Ok(()); }
        if self.live.saving || self.live.editing || current.session != previous.session || current.local != previous.local {
            return Err("Debug settings changed during the build. Finish editing and reload Setup.".into());
        }
        let mut next = current.clone();
        next.session.clone_from(&saved.session);
        next.local.clone_from(&saved.local);
        self.live.saved_setup = Some(next.clone());
        self.live.firmware_undo = None;
        if self.live.single_core.as_ref().is_some_and(|role| next.session.core(role).is_none()) {
            self.live.single_core = (next.session.cores.len() == 1).then(|| next.session.cores[0].role.clone());
        }
        let configuration = crate::ConfigurationState::Configured(next.session.clone());
        if self.recordings.active() {
            self.recordings.original_setup = Some(Some(next));
            self.recordings.original_configuration = Some(configuration);
        } else {
            self.live.inputs.retain(|_, input| next.session.core(&input.selection.core_role).is_some());
            self.live.form = None;
            self.live.setup = Some(next);
            self.set_configuration(configuration, cx);
            self.refresh_readiness(cx);
        }
        cx.notify();
        Ok(())
    }

    /// Reopening a project must not navigate to Debug or change a manual choice.
    pub fn restore_build_images(&mut self, artifacts: LaunchArtifacts, cx: &mut Context<Self>) -> bool {
        let Some(setup) = self.live.setup.as_ref() else { return false; };
        if self.recordings.active() || self.live.saving || self.live.editing
            || self.live.snapshot.connection.is_some() || self.live.firmware_save.is_some()
            || !self.follows_build(artifacts.source().root()) || !matches_saved_firmware(setup, &artifacts)
            || artifacts.apply(setup).is_err()
        {
            return false;
        }
        self.live.available_build = Some(artifacts.clone());
        self.live.next_launch = Some(artifacts);
        self.refresh_readiness(cx);
        cx.notify();
        true
    }

    pub fn offer_build_images(&mut self, artifacts: LaunchArtifacts, cx: &mut Context<Self>) {
        if self.build_project().is_none_or(|setup| {
            !bkpt_debug_runtime::launch::same_project_root(&setup.root, artifacts.source().root())
        }) {
            self.live
                .snapshot
                .record_error("Prepared build belongs to a different or closed project".into());
            cx.notify();
            return;
        }
        if self.recordings.active() {
            self.recordings.pending_build = Some(artifacts);
            return;
        }
        self.live.build_core_reuse.clear();
        if let Some(save) = &mut self.live.firmware_save {
            save.launch = Some(artifacts.clone());
            save.reuse = self.live.build_core_reuse.clone();
            save.undo = None;
        }
        self.live.firmware_undo = None;
        if self.live.setup.as_ref().is_some_and(|setup| artifacts.needs_draft_connection_choice(setup)) {
            self.live.target_section = Some(crate::live_targets::TargetSection::Firmware);
        }
        self.live.available_build = Some(artifacts.clone());
        self.live.next_launch = Some(artifacts);
        self.refresh_readiness(cx);
        cx.notify();
    }

    pub(crate) fn next_launch_setup(&self) -> Result<Setup, String> {
        let setup = self.live.setup.as_ref().ok_or("Open a project first")?;
        match &self.live.next_launch {
            Some(artifacts) => artifacts.apply(setup),
            None => Ok(setup.clone()),
        }
    }

    pub(crate) fn discovery_setup(&self) -> Option<Setup> {
        // A role mismatch must not prevent discovery needed to configure it.
        self.next_launch_setup()
            .ok()
            .or_else(|| self.live.setup.clone())
    }

    pub(crate) fn source_setup(&self) -> Option<&Setup> {
        if self.recordings.active() {
            return self.live.setup.as_ref();
        }
        self.live
            .snapshot
            .launch_setup
            .as_deref()
            .or(self.live.preview_launch.as_ref())
            .or(self.live.setup.as_ref())
    }

    pub(crate) fn sync_build_preview(&mut self, cx: &mut Context<Self>) {
        if self.recordings.active()
            || self.live.saving
            || self.live.editing
            || self.live.snapshot.connection.is_some()
            || self.live.snapshot.busy.is_some()
        {
            return;
        }
        let Some(runtime) = &self.live.runtime else {
            return;
        };
        let desired = self.live.preview_launch.clone().or(self.live.setup.clone());
        if desired == self.live.preview_sent {
            return;
        }
        if let Some(setup) = desired {
            match runtime.send(bkpt_debug_runtime::Command::UpdateConfiguration(
                setup.clone(),
            )) {
                Ok(()) => self.live.preview_sent = Some(setup),
                Err(error) => self.live.snapshot.record_error(error),
            }
        }
        cx.notify();
    }

    pub fn follows_build(&self, root: &std::path::Path) -> bool {
        self.build_project().is_some_and(|setup| bkpt_debug_runtime::launch::same_project_root(&setup.root, root) && setup.session.cores.iter().any(|core|
            core.images.iter().any(bkpt_debug_runtime::launch::follows_build)))
    }

    pub fn source_build_guard(&self) -> Option<LaunchArtifacts> {
        self.source_setup()?.launch_artifacts.clone()
    }

    pub(crate) fn use_manual_images(&mut self, cx: &mut Context<Self>) {
        if self.live.saving { return; }
        self.live.firmware_undo = None;
        self.live.next_launch = None;
        self.live.build_core_reuse.clear();
        self.refresh_readiness(cx);
        cx.notify();
    }

    pub fn finish_follow_build(&mut self, expected: &Setup, target: ImageTarget, cx: &mut Context<Self>) {
        if self.recordings.active() {
            self.show_debug_error("Leave Recorded mode to review and follow the prepared firmware.".into(), cx);
            return;
        }
        if !self.live.setup.as_ref().is_some_and(|current| current.root == expected.root && current.session == expected.session && current.local == expected.local) {
            self.show_debug_error("Firmware settings changed while building. Review the new output before following it.".into(), cx);
            return;
        }
        if let Err(error) = self.follow_build_image(target, cx) { self.show_debug_error(error, cx); }
    }

    pub(crate) fn follow_build_image(&mut self, target: ImageTarget, cx: &mut Context<Self>) -> Result<(), String> {
        let artifacts = self.live.available_build.as_ref().ok_or("Build for debug to prepare this image")?;
        let current = self.live.setup.as_ref().ok_or("Open a project first")?;
        let mapped = artifacts.follow_target(current, &target).ok_or_else(|| format!(
            "No build output for {}/{}. Choose Add build mappings in CPUs & firmware.", target.core_role.0, target.image_id.0
        ))?;
        let setup = artifacts.follow_image(current, mapped)?;
        self.save_firmware_choice(setup, Some(artifacts.clone()), self.live.single_core.clone(), cx)
    }

    pub(crate) fn adopt_build_roles(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if self.recordings.active()
            || self.live.snapshot.connection.is_some()
            || self.live.snapshot.busy.is_some()
            || self.live.saving
            || self.live.editing
        {
            return Err(
                "Disconnect and finish editing before adding debug cores and images".into(),
            );
        }
        let artifacts = self
            .live
            .next_launch
            .as_ref()
            .ok_or("Build for debug first")?;
        let setup = artifacts.adopt_with_reuse(self.live.setup.as_ref().ok_or("Open a project first")?, &self.live.build_core_reuse)?;
        let role = self.live.single_core.as_ref().and_then(|selected| self.live.build_core_reuse.get(selected))
            .map(|target| target.core_role.clone()).or_else(|| self.live.single_core.clone());
        self.save_firmware_choice(setup, Some(artifacts.clone()), role, cx)
    }

    pub fn setup_save_base(&self) -> Option<&Setup> {
        self.live.firmware_save.as_ref().map(|save| &save.expected).or(self.live.saved_setup.as_ref())
    }

    pub(crate) fn save_firmware_choice(&mut self, setup: Setup, launch: Option<LaunchArtifacts>, role: Option<CoreRole>, cx: &mut Context<Self>) -> Result<(), String> {
        let previous = self.live.setup.clone().ok_or("Open a project first")?;
        let undo = FirmwareUndo {
            previous: previous.clone(), applied: setup.clone(), role: self.live.single_core.clone(),
            launch: self.live.next_launch.clone(), reuse: self.live.build_core_reuse.clone(),
        };
        self.persist_firmware(setup, FirmwareSave { expected: previous, reuse: Default::default(), launch, role, undo: Some(undo) }, cx)
    }

    pub(crate) fn undo_firmware_choice(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let undo = self.live.firmware_undo.clone().ok_or("No firmware change to undo")?;
        let mut setup = self.live.setup.clone().ok_or("Open a project first")?;
        if setup.root != undo.applied.root || setup.session != undo.applied.session || setup.local != undo.applied.local {
            return Err("Debug settings have changed since the firmware choice".into());
        }
        setup.session = undo.previous.session;
        setup.local = undo.previous.local;
        self.persist_firmware(setup, FirmwareSave { expected: undo.applied, reuse: undo.reuse, launch: undo.launch, role: undo.role, undo: None }, cx)
    }

    fn persist_firmware(&mut self, setup: Setup, change: FirmwareSave, cx: &mut Context<Self>) -> Result<(), String> {
        if self.recordings.active() || self.live.snapshot.connection.is_some() || self.live.snapshot.busy.is_some() || self.live.saving || self.live.editing {
            return Err("Disconnect and finish editing before changing firmware".into());
        }
        self.live.firmware_save = Some(change);
        self.live.form = None;
        self.live.saving = true;
        // Saving build roles must not enumerate probes or scan hardware.
        self.live.session_saving = true;
        cx.emit(DebugEvent::SaveSetup(Box::new(setup)));
        cx.notify();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{DebugWorkspace, ImageTarget, LaunchArtifacts, Setup};
    use gpui::{AppContext, TestAppContext};
    use bkpt_debug_runtime::launch::{ImageSet, LaunchImage};
    use std::{path::{Path, PathBuf}, sync::{Arc, atomic::AtomicBool}};

    #[derive(Debug)]
    struct PreparedImage {
        root: PathBuf,
        image: LaunchImage,
    }

    impl ImageSet for PreparedImage {
        fn root(&self) -> &Path { &self.root }
        fn label(&self) -> &str { "Debug" }
        fn images(&self) -> &[LaunchImage] { std::slice::from_ref(&self.image) }
        fn verify(&self, _: &AtomicBool) -> Result<(), String> { Ok(()) }
        fn editor_path(&self, _: &Path) -> Option<PathBuf> { None }
        fn compiled_path(&self, _: &ImageTarget, _: &Path) -> Result<Option<PathBuf>, String> { Ok(None) }
    }

    #[gpui::test]
    fn build_completed_during_replay_uses_restored_live_roles(cx: &mut TestAppContext) {
        let entity = cx.new(|_| DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let root = std::env::temp_dir().join("studio-replay-build-project");
            let mut live = Setup::draft(root.clone());
            let core = &mut live.session.cores[0];
            core.label = "Controller".into();
            core.images[0].elf = "bkpt-build:/app".into();
            core.images[0].extra.insert("bkptBuildManaged".into(), true.into());
            let image = LaunchImage {
                target: ImageTarget { core_role: "controller".into(), image_id: "app".into() },
                path: root.join("prepared.elf"), source_path: root.join("build/app.elf"),
                core_label: core.label.clone(), image_label: "app".into(), security: None,
            };
            let artifacts = LaunchArtifacts::new(Arc::new(PreparedImage { root: root.clone(), image })).unwrap();
            let mut saved = live.clone();
            saved.session.cores[0].role = "controller".into();
            saved.session.cores[0].images[0].elf = "build/app.elf".into();
            assert!(super::matches_saved_firmware(&saved, &artifacts));
            saved.session.cores[0].images[0].elf = "release/app.elf".into();
            assert!(!super::matches_saved_firmware(&saved, &artifacts));
            let mut recorded = Setup::draft(root.clone());
            recorded.session.cores[0].role = "recorded-1".into();
            workspace.live.setup = Some(live.clone());
            workspace.live.preview_launch = Some(live.clone());
            workspace.suspend_live_presentation();
            workspace.recordings.path = Some(root.join("session.sqlite"));
            workspace.live.setup = Some(recorded.clone());

            assert!(workspace.follows_build(&root));
            workspace.offer_build_images(artifacts.clone(), cx);
            assert_eq!(workspace.source_setup(), Some(&recorded));
            assert!(workspace.live.next_launch.is_none());
            assert!(workspace.live.build_core_reuse.is_empty());

            workspace.close_recording(cx);
            assert_eq!(workspace.live.setup.as_ref(), Some(&live));
            assert_eq!(workspace.live.next_launch.as_ref(), Some(&artifacts));
            assert!(workspace.live.build_core_reuse.is_empty(), "matching labels cannot choose a role");
            assert_eq!(workspace.live.setup.as_ref().unwrap().session.cores[0].role.0, "application");
        });
    }

    #[gpui::test]
    fn stand_alone_flash_must_finish_before_entering_replay(cx: &mut TestAppContext) {
        let entity = cx.new(|_| DebugWorkspace::new());
        entity.update(cx, |workspace, cx| {
            let cancel = Arc::new(AtomicBool::new(false));
            workspace.set_flash_cancel(Some(cancel.clone()), cx);
            workspace.open_recording("session.sqlite".into(), cx);
            assert!(!workspace.recordings.active());
            assert!(workspace.recordings.original_setup.is_none());
            assert!(workspace.recordings.error.as_deref().unwrap().contains("flash command"));
            assert!(Arc::ptr_eq(workspace.live.flash_cancel.as_ref().unwrap(), &cancel));
            assert!(!cancel.load(std::sync::atomic::Ordering::Relaxed));
        });
    }
}
