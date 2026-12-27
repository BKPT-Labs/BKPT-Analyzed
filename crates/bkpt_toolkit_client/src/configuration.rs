// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, ensure};
use bkpt_debug_model::config::{CoreConfig, ImageConfig, ImageTarget};
use bkpt_debug_runtime::{config::Setup, launch::follows_build};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use bkpt_build::{settings, storage::{FileSnapshot, SettingsLease}};

/// Read the Studio session and its bindings without writing the project.
pub fn load_project(root: &Path, toolkit: PathBuf) -> Result<Setup> {
    ensure!(
        root.is_absolute() && toolkit.is_absolute(),
        "Choose absolute project and Toolkit paths"
    );
    load_workspace(root, Some(toolkit))
}

pub fn load_settings(root: &Path) -> Result<Map<String, Value>> {
    ensure!(root.is_absolute(), "Choose an absolute project path");
    read_settings(&FileSnapshot::read(settings::path(root))?)
}

fn read_settings(snapshot: &FileSnapshot) -> Result<Map<String, Value>> {
    serde_json::from_slice(snapshot.bytes().filter(|bytes| !bytes.is_empty()).unwrap_or(b"{}"))
        .with_context(|| format!("Invalid settings object in {}", snapshot.path().display()))
}

pub fn load_workspace(root: &Path, toolkit: Option<PathBuf>) -> Result<Setup> {
    decode_setup(root, toolkit, &load_settings(root)?)
}

/// The build owns the image list. Debug owns connections, manual files and
/// session choices. A build reference contains no machine output path.
#[derive(Default)]
struct ProjectFirmware {
    cores: Vec<CoreConfig>,
    inactive: std::collections::BTreeSet<ImageTarget>,
}

/// Decode the exact settings revision that Build read or committed.
pub fn workspace_snapshot(root: &Path, snapshot: &FileSnapshot) -> Result<Setup> {
    decode_setup(root, None, &read_settings(snapshot)?)
}

impl ProjectFirmware {
    fn new(project: &bkpt_build::BuildProject, configuration: &str) -> Self {
        let mut cores = Vec::new();
        let Some(config) = project.configurations.iter().find(|item| item.id == configuration) else {
            return Self::default();
        };
        let active: std::collections::BTreeSet<_> = config.images.iter().map(|item| &item.image).collect();
        if active.is_empty() { return Self::default(); }
        let mut inactive = std::collections::BTreeSet::new();
        for processor in &project.processors {
            let images: Vec<_> = project.images.iter()
                .filter(|image| image.key.core_role == processor.id)
                .map(|image| {
                    if !active.contains(&image.key) {
                        inactive.insert(ImageTarget {
                            core_role: processor.id.as_str().into(), image_id: image.key.image_id.as_str().into(),
                        });
                    }
                    let mut output = ImageConfig {
                        id: image.key.image_id.as_str().into(),
                        elf: format!("bkpt-build:{}/{}", processor.id, image.key.image_id),
                        extra: Default::default(),
                    };
                    output.extra.insert("bkptBuildManaged".into(), true.into());
                    output.extra.insert("label".into(), image.label.clone().into());
                    output.extra.insert("bkptBuildLabel".into(), image.label.clone().into());
                    if let Some(domain) = &image.security_domain {
                        output.extra.insert("security".into(), domain.clone().into());
                    }
                    output
                }).collect();
            let Some(first) = images.first() else { continue };
            let mut core = CoreConfig {
                role: processor.id.as_str().into(), label: processor.label.clone(),
                primary_image: first.id.clone(), images, run_to: None, extra: Default::default(),
            };
            core.extra.insert("bkptBuildLabel".into(), processor.label.clone().into());
            cores.push(core);
        }
        Self { cores, inactive }
    }

    fn read(settings: &Map<String, Value>) -> Self {
        // An unfinished recipe must not prevent opening a debug-only session.
        let Some(build) = settings.get("build") else { return Self::default() };
        let Some(project) = build.get("project").and_then(|value|
            serde_json::from_value::<bkpt_build::BuildProject>(value.clone()).ok())
            .filter(|project| project.validate().is_ok()) else { return Self::default() };
        let selected = build.pointer("/local/activeConfiguration").and_then(Value::as_str)
            .filter(|id| project.configurations.iter().any(|config| config.id == *id))
            .or_else(|| project.configurations.first().map(|item| item.id.as_str()));
        selected.map(|id| Self::new(&project, id)).unwrap_or_default()
    }

    fn select_active(&self, setup: &mut Setup) -> Result<()> {
        if self.inactive.is_empty() { return Ok(()); }
        if setup.uses_jlink_library() {
            // Validate the full inventory on load and in the save transaction.
            // Filtering first could hide another owner of the SDK endpoint.
            setup.effective_config().map_err(anyhow::Error::msg)?;
        }
        let role_count = setup.session.cores.len();
        for core in &mut setup.session.cores {
            core.images.retain(|image| !self.inactive.contains(&ImageTarget {
                core_role: core.role.clone(), image_id: image.id.clone(),
            }));
        }
        trim_targets(setup);
        setup.local.has_inactive_cores = setup.session.cores.len() < role_count;
        setup.effective_config().map_err(anyhow::Error::msg)?;
        Ok(())
    }

    // A save from one configuration must leave the others' choices intact.
    fn retain_inactive(&self, setup: &mut Setup, stored: Setup) {
        for mut old in stored.session.cores {
            old.images.retain(|image| self.inactive.contains(&ImageTarget {
                core_role: old.role.clone(), image_id: image.id.clone(),
            }));
            if old.images.is_empty() { continue; }
            if let Some(core) = setup.session.cores.iter_mut().find(|core| core.role == old.role) {
                if core.images.len() == 1 && old.images.iter().any(|image| image.id == old.primary_image) {
                    core.primary_image = old.primary_image;
                }
                if core.run_to.is_none() && old.run_to.as_ref().is_some_and(|run|
                    old.images.iter().any(|image| image.id == run.image_id)) {
                    core.run_to = old.run_to;
                }
                for image in old.images {
                    if let Some(path) = stored.local.cores.get(&core.role).and_then(|binding| binding.image_paths.get(&image.id)) {
                        setup.local.cores.entry(core.role.clone()).or_default().image_paths.insert(image.id.clone(), path.clone());
                    }
                    core.images.push(image);
                }
            } else {
                if let Some(binding) = stored.local.cores.get(&old.role) {
                    setup.local.cores.insert(old.role.clone(), binding.clone());
                }
                setup.session.cores.push(old);
            }
        }
        for mut old in stored.session.breakpoints {
            old.targets.retain(|target| self.inactive.contains(target));
            if old.targets.is_empty() { continue; }
            if let Some(point) = setup.session.breakpoints.iter_mut().find(|point| point.id == old.id) {
                for target in old.targets {
                    let key = format!("{}/{}", target.core_role.0, target.image_id.0);
                    if let Some(condition) = old.conditions.get(&key) {
                        point.conditions.insert(key, condition.clone());
                    }
                    point.targets.push(target);
                }
            } else {
                setup.session.breakpoints.push(old);
            }
        }
    }

    fn apply(&self, setup: &mut Setup) -> Result<()> {
        if self.cores.is_empty() { return Ok(()); }
        if setup.has_draft_firmware() {
            let placeholder = setup.session.cores[0].role.clone();
            if let Some(binding) = setup.local.cores.get(&placeholder)
                && (binding.endpoint.is_some() || binding.cpuid.is_some()) {
                let [only] = self.cores.as_slice() else {
                    // The existing explicit connection chooser owns this case.
                    return Ok(());
                };
                if only.role != placeholder {
                    if setup.local.cores.contains_key(&only.role) { return Ok(()); }
                    setup.local.cores.insert(only.role.clone(), binding.clone());
                }
            }
            if !self.cores.iter().any(|core| core.role == placeholder) {
                setup.local.cores.remove(&placeholder);
            }
            setup.session.cores.clear();
        }
        for core in &mut setup.session.cores {
            let output = self.cores.iter().find(|item| item.role == core.role);
            core.images.retain(|image| !follows_build(image)
                || output.is_some_and(|item| item.images.iter().any(|other| other.id == image.id)));
            for image in &mut core.images {
                if !follows_build(image) {
                    image.extra.insert("bkptManualWithBuild".into(), true.into());
                }
            }
        }
        for declared in &self.cores {
            let Some(core) = setup.session.cores.iter_mut().find(|core| core.role == declared.role) else {
                setup.session.cores.push(declared.clone());
                continue;
            };
            if core.extra.get("bkptBuildLabel").and_then(Value::as_str) == Some(&core.label) {
                core.label.clone_from(&declared.label);
                core.extra.insert("bkptBuildLabel".into(), declared.label.clone().into());
            }
            for output in &declared.images {
                let Some(image) = core.images.iter_mut().find(|image| image.id == output.id) else {
                    core.images.push(output.clone());
                    continue;
                };
                if !follows_build(image) { continue; }
                image.extra.remove("security");
                if image.extra.get("label") == image.extra.get("bkptBuildLabel") {
                    image.extra.remove("label");
                }
                for (key, value) in &output.extra {
                    if key != "label" || !image.extra.contains_key(key) {
                        image.extra.insert(key.clone(), value.clone());
                    }
                }
                image.elf.clone_from(&output.elf);
                if let Some(binding) = setup.local.cores.get_mut(&core.role) {
                    binding.image_paths.remove(&image.id);
                }
            }
        }
        trim_targets(setup);
        Ok(())
    }
}

fn trim_targets(setup: &mut Setup) {
    setup.session.cores.retain(|core| !core.images.is_empty());
    for core in &mut setup.session.cores {
        if !core.images.iter().any(|image| image.id == core.primary_image) {
            core.primary_image = core.images[0].id.clone();
        }
        core.run_to = core.run_to.take().filter(|run| core.images.iter().any(|image| image.id == run.image_id));
    }
    setup.local.cores.retain(|role, binding| {
        let Some(core) = setup.session.core(role) else { return false };
        binding.image_paths.retain(|id, _| core.images.iter().any(|image| &image.id == id));
        true
    });
    let cores = &setup.session.cores;
    for point in &mut setup.session.breakpoints {
        point.targets.retain(|target| cores.iter().any(|core| core.role == target.core_role
            && core.images.iter().any(|image| image.id == target.image_id)));
        point.conditions.retain(|key, _| point.targets.iter().any(|target|
            *key == format!("{}/{}", target.core_role.0, target.image_id.0)));
    }
    setup.session.breakpoints.retain(|point| !point.targets.is_empty());
}

fn decode_setup(root: &Path, toolkit: Option<PathBuf>, settings: &Map<String, Value>) -> Result<Setup> {
    let inventory = ProjectFirmware::read(settings);
    let mut setup = decode_inventory(root, toolkit, settings, &inventory)?;
    inventory.select_active(&mut setup)?;
    setup.restore_target_profile().map_err(anyhow::Error::msg)?;
    // Agent attach and trace configuration can use the saved setup
    // directly, before the engineer has ever opened the CPU picker.
    if setup.uses_jlink_library() {
        setup.bind_default_endpoint();
    }
    setup.effective_config().map_err(anyhow::Error::msg)?;
    Ok(setup)
}

fn decode_inventory(root: &Path, toolkit: Option<PathBuf>, settings: &Map<String, Value>, inventory: &ProjectFirmware) -> Result<Setup> {
    let empty = Value::Object(Map::new());
    let debug = settings.get("debug").unwrap_or(&empty);
    ensure!(debug.is_object(), "Debug settings must contain an object");
    let mut defaults = Setup::draft(root.to_owned()).session;
    if !inventory.cores.is_empty() { defaults.cores.clone_from(&inventory.cores); }
    let mut session = debug.get("session").cloned().unwrap_or(serde_json::to_value(&defaults)?);
    if let Some(object) = session.as_object_mut().filter(|_| !inventory.cores.is_empty()) {
        object.entry("cores").or_insert(serde_json::to_value(&defaults.cores)?);
    }
    let mut setup = Setup {
        launch_artifacts: None,
        app_toolkit: toolkit,
        app_tools: Default::default(),
        app_simulators: Vec::new(),
        probes: Default::default(),
        record_sessions: false,
        record_full_stack_frames: false,
        record_rtos_tasks: false,
        record_instruction_trace: false,
        root: root.to_owned(),
        session: serde_json::from_value(session).context("Invalid Studio debug session")?,
        local: debug
            .get("sessionLocal")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .context("Invalid Studio local target bindings")?
            .unwrap_or_default(),
    };
    if debug.pointer("/session/cores").is_none() {
        for core in &mut setup.session.cores {
            if let Some(binding) = setup.local.cores.get(&core.role) {
                for image in &mut core.images {
                    if binding.image_paths.contains_key(&image.id) {
                        image.extra.remove("bkptBuildManaged");
                        image.extra.insert("bkptManualWithBuild".into(), true.into());
                    }
                }
            }
        }
    }
    inventory.apply(&mut setup)?;
    migrate_discovery(&mut setup);
    Ok(setup)
}

/// Save both debug blocks together while retaining other settings.
pub fn save_setup(setup: Setup) -> Result<Setup, String> {
    save_setup_if_current(setup, None)
}

pub fn save_setup_if_current(mut setup: Setup, previous: Option<&Setup>) -> Result<Setup, String> {
    migrate_discovery(&mut setup);
    if setup.launch_artifacts.is_some() {
        return Err("Prepared build images are launch-only; save the original target settings instead".into());
    }
    setup.effective_config()?;
    for core in &setup.session.cores {
        for image in &core.images {
            let path = &image.elf;
            if path == &format!("bkpt-build:{}/{}", core.role.0, image.id.0) { continue; }
            if path.starts_with(['/', '\\']) || path.contains(':') {
                return Err("Debug session images require relative paths or the image's build reference; use sessionLocal image overrides for absolute ELFs".into());
            }
        }
    }
    for path in setup.session.breakpoints.iter().map(|point| point.source.as_str()) {
        if path.starts_with(['/', '\\']) || path.contains(':') {
            return Err("Debug breakpoint sources require relative paths".into());
        }
    }
    // Build and debugger saves share one lock and merge their own sections into
    // the current bytes. A lock sidecar survives each atomic settings replacement.
    let root = setup.root.clone();
    update_settings(&root, previous, |settings| {
        let inventory = ProjectFirmware::read(settings);
        if !inventory.inactive.is_empty() || setup.uses_jlink_library() {
            let mut stored = decode_inventory(&root, None, settings, &inventory)?;
            stored.probes = setup.probes.clone();
            if setup.uses_jlink_library() {
                check_jlink_retarget(&stored, &inventory, &setup.local.hardware.device)?;
            }
            if !inventory.inactive.is_empty() {
                inventory.retain_inactive(&mut setup, stored);
            }
        }
        inventory.apply(&mut setup)?;
        let mut session = serde_json::to_value(&setup.session)?;
        if !inventory.cores.is_empty() && setup.session.cores == inventory.cores {
            session.as_object_mut().context("Invalid session")?.remove("cores");
        }
        let entries = [
            SettingsEntry { section: "debug", key: "session", value: Some(session) },
            SettingsEntry { section: "debug", key: "sessionLocal", value: Some(serde_json::to_value(&setup.local)?) },
        ];
        save_settings_entries(settings, &entries, None)?;
        let disk = decode_setup(&root, None, settings)?;
        setup.session = disk.session;
        setup.local = disk.local;
        Ok(())
    }).map_err(|error| format!("{error:#}"))?;
    Ok(setup)
}

// The device selects the physical CPU. Check the previous hardware profile
// before filtering or removing any roles, even when returning from a simulator.
fn check_jlink_retarget(stored: &Setup, inventory: &ProjectFirmware, device: &str) -> Result<()> {
    let mut hardware;
    let previous = if stored.uses_simulator() {
        hardware = stored.clone();
        // The parked profile contains only the roles visible when switching.
        // Use the same projection and merge as a normal hardware edit.
        inventory.select_active(&mut hardware)?;
        hardware.select_target("cortex-m", "jlink").map_err(anyhow::Error::msg)?;
        if !inventory.inactive.is_empty() {
            inventory.retain_inactive(&mut hardware, stored.clone());
        }
        &hardware
    } else {
        stored
    };
    if previous.uses_jlink_library() && previous.session.cores.len() > 1
        && previous.local.hardware.device.trim() != device.trim()
        && let Some((role, _)) = previous.local.cores.iter()
            .find(|(_, binding)| binding.endpoint.as_deref() == Some("default"))
    {
        anyhow::bail!("Clear the default J-Link connection for {} before changing the SEGGER device, then select its CPU again", role.0);
    }
    Ok(())
}

/// One `section.key` value in a native `.bkpt` settings file; `None` removes it.
pub struct SettingsEntry<'a> {
    pub section: &'a str,
    pub key: &'a str,
    pub value: Option<Value>,
}

/// Writes through the same lock and conflict checks as debugger saves,
/// keeping every other key in each file. Files whose value is already current
/// are not rewritten.
pub fn save_entries(root: &Path, entries: &[SettingsEntry]) -> Result<()> {
    update_settings(root, None, |settings| save_settings_entries(settings, entries, None))
}

/// Update the config leaf under the same workspace writer lease as other project settings.
pub fn save_viewalyzer_config(root: &Path, config: &Path) -> Result<()> {
    let path = config.strip_prefix(root).unwrap_or(config);
    let entry = SettingsEntry { section: "debug", key: "vaTrace",
        value: Some(serde_json::to_value(path)?) };
    update_settings(root, None, |settings| save_settings_entries(settings, &[entry], Some("configPath")))
}

fn update_settings(
    root: &Path, previous: Option<&Setup>, edit: impl FnOnce(&mut Map<String, Value>) -> Result<()>,
) -> Result<()> {
    let root = root.canonicalize().context("Cannot open project directory")?;
    let lease = SettingsLease::acquire(&root)?;
    let original = FileSnapshot::read(settings::path(&root))?;
    let before = read_settings(&original)?;
    if let Some(previous) = previous {
        let current = decode_setup(&root, None, &before)?;
        ensure!(current.session == previous.session && current.local == previous.local,
            "Debug settings changed on disk. Reload Setup before saving.");
    }
    let mut settings = before.clone();
    edit(&mut settings)?;
    if settings == before { return Ok(()); }
    let mut bytes = serde_json::to_vec_pretty(&settings)?;
    bytes.push(b'\n');
    lease.replace(&original, &bytes)?;
    Ok(())
}

fn save_settings_entries(
    settings: &mut Map<String, Value>, entries: &[SettingsEntry], leaf: Option<&str>,
) -> Result<()> {
    for entry in entries {
        match &entry.value {
            Some(value) => {
                let section = settings
                    .entry(entry.section)
                    .or_insert_with(|| Value::Object(Map::new()))
                    .as_object_mut()
                    .with_context(|| format!("{} settings must contain an object", entry.section))?;
                if let Some(leaf) = leaf {
                    section.entry(entry.key).or_insert_with(|| Value::Object(Map::new())).as_object_mut()
                        .with_context(|| format!("{} must be an object", entry.key))?.insert(leaf.into(),value.clone());
                } else { section.insert(entry.key.into(), value.clone()); }
            }
            None => {
                let emptied = match settings.get_mut(entry.section) {
                    Some(Value::Object(section)) => {
                        section.remove(entry.key).is_some() && section.is_empty()
                    }
                    Some(_) => anyhow::bail!("{} settings must contain an object", entry.section),
                    None => false,
                };
                if emptied {
                    settings.remove(entry.section);
                }
            }
        }
    }
    Ok(())
}

// ROM topology and chip capabilities are portable observations. Keep the
// original probe identity in the record so restoration still validates it.
fn migrate_discovery(setup: &mut Setup) {
    if let Some(discovery) = setup.local.extra.remove("targetDiscovery") {
        setup.session.extra.entry("targetDiscovery").or_insert(discovery);
    }
}
