// SPDX-License-Identifier: GPL-3.0-or-later
//! IDE defaults and local trust decisions. Project tools live in .bkpt/bkpt.json.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub build_tools: BTreeMap<String, String>,
    #[serde(skip)]
    pub tool_notice: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trusted_tools: BTreeMap<PathBuf, BTreeMap<String, String>>,
    #[serde(skip)]
    pub project_tools: BTreeMap<PathBuf, ProjectTools>,
    #[serde(skip)]
    pub project_tool_versions: BTreeMap<String, String>,
    /// Starting choice for new commands. Existing flash profiles pin the reviewed executable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flash_program: Option<PathBuf>,
    pub viewalyzer_path: Option<PathBuf>,
    pub viewalyzer_enabled: bool,
    /// Stable identifiers of collapsed sections in the Studio Views menu.
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub collapsed_view_sections: std::collections::BTreeSet<String>,
    pub toolkit_path: Option<PathBuf>,
    pub tools: crate::toolchain::ToolPaths,
    pub record_sessions: bool,
    pub record_full_stack_frames: bool,
    pub record_rtos_tasks: bool,
    pub record_instruction_trace: bool,
    /// Simulators registered on this computer. Projects name one by `id`.
    pub simulators: Vec<SimulatorInstance>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Trust is granted per reviewed binding. A changed path or simulator
/// environment from another checkout must never silently authorize execution.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProjectTools {
    pub paths: BTreeMap<String, PathBuf>,
    pub simulators: Vec<SimulatorInstance>,
}

/// A simulator the user registered on this computer: which Toolkit provider
/// descriptor drives it, where its executable is and the environment it needs.
/// Projects select a registration by ID.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SimulatorInstance {
    pub id: String,
    pub provider: String,
    pub label: String,
    pub executable: PathBuf,
    pub env: BTreeMap<String, String>,
}
impl SimulatorInstance {
    /// Shape checks that hold whatever is installed: ids, name and the
    /// environment, by the same rules Toolkit applies to the request.
    pub fn validate(&self) -> Result<(), String> {
        let word = |value: &str, what: &str| -> Result<(), String> {
            let plain = value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if value.is_empty() || value.len() > 64 || !plain {
                return Err(format!(
                    "The simulator {what} must be 1 to 64 lowercase letters, digits or dashes"
                ));
            }
            Ok(())
        };
        word(&self.id, "id")?;
        word(&self.provider, "provider")?;
        if self.label.trim().is_empty() || self.label.chars().count() > 80 {
            return Err("Give the simulator a name of up to 80 characters".into());
        }
        if !self.executable.is_absolute() {
            return Err("Choose the full path to the simulator executable".into());
        }
        bkpt_client::protocol::simulator::environment(&self.env).map_err(|error| error.message)
    }

    /// The executable as Toolkit will spawn it: the spelling the user chose
    /// (an installation symlink keeps following upgrades), with `.exe` added
    /// where Windows resolved it, so readiness and Toolkit check the same file.
    pub fn resolved_executable(&self) -> Result<PathBuf, String> {
        let resolved = crate::config::executable(&self.executable.to_string_lossy(), Path::new(""))
            .map_err(|_| {
                format!(
                    "Cannot use {}. Choose an existing simulator executable.",
                    self.executable.display()
                )
            })?;
        let gained_exe = self.executable.extension().is_none()
            && resolved
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
        Ok(if gained_exe {
            self.executable.with_extension("exe")
        } else {
            self.executable.clone()
        })
    }
}

/// Every preference save is a read-modify-write of one file; serialising them
/// in this process keeps a registration save from discarding a concurrent
/// tool-path save, or the reverse.
static SETTINGS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn settings_guard() -> std::sync::MutexGuard<'static, ()> {
    SETTINGS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn tool_document(root: &Path) -> Result<(bkpt_build::storage::FileSnapshot, serde_json::Value, ProjectTools), String> {
    let file = bkpt_build::storage::FileSnapshot::read(bkpt_build::settings::path(root))
        .map_err(|e| format!("{e:#}"))?;
    let doc: serde_json::Value = serde_json::from_slice(file.bytes().filter(|b| !b.is_empty()).unwrap_or(b"{}"))
        .map_err(|e| format!("Cannot read bkpt.json: {e}"))?;
    if !doc.is_object() || doc.get("debug").is_some_and(|section| !section.is_object()) {
        return Err("Invalid debug settings in bkpt.json".into());
    }
    let tools: ProjectTools = doc.pointer("/debug/tools").cloned().map(serde_json::from_value).transpose()
        .map_err(|e| format!("Invalid project tools in bkpt.json: {e}"))?.unwrap_or_default();
    let mut ids = std::collections::BTreeSet::new();
    if tools.simulators.iter().any(|item| !ids.insert(&item.id)) || tools.paths.keys().any(|key| key.starts_with("sim/")) {
        return Err("Conflicting project tool identifiers in bkpt.json".into());
    }
    Ok((file, doc, tools))
}

impl ProjectTools {
    fn fingerprints(&self) -> BTreeMap<String, String> {
        fn digest(value: &impl Serialize) -> Option<String> {
            use sha2::{Digest, Sha256};
            serde_json::to_vec(value).ok().map(|bytes| format!("{:x}", Sha256::digest(bytes)))
        }
        self.paths.iter().filter_map(|(key, path)| Some((key.clone(), digest(path)?)))
            .chain(self.simulators.iter().filter_map(|item| Some((format!("sim/{}", item.id), digest(item)?))))
            .collect()
    }
}

impl AppSettings {
    fn read_project(&mut self, root: &Path) {
        self.project_tools.remove(root);
        self.tool_notice = None;
        self.project_tool_versions.clear();
        let mut tools = match tool_document(root) {
            Ok((_, _, tools)) => tools,
            Err(error) => { self.tool_notice = Some(error); return; }
        };
        let trusted = self.trusted_tools.get(root);
        self.project_tool_versions = tools.fingerprints();
        let fingerprints = &self.project_tool_versions;
        let mut skipped = Vec::new();
        let mut approved = |key: &str| {
            if trusted.and_then(|entries| entries.get(key)).is_some_and(|saved| fingerprints.get(key) == Some(saved)) {
                true
            } else {
                skipped.push(key.to_owned());
                false
            }
        };
        tools.paths.retain(|key, _| approved(key));
        tools.simulators.retain(|item| approved(&format!("sim/{}", item.id)));
        if !skipped.is_empty() {
            self.tool_notice = Some(format!("Unreviewed project tools ({}). IDE defaults apply until you choose and save these tools on this computer.", skipped.join(", ")));
        }
        if tools != ProjectTools::default() { self.project_tools.insert(root.to_owned(), tools); }
    }

    fn save_scoped(
        path: &Path, root: Option<&Path>, keys: Vec<String>,
        expected: Option<&BTreeMap<String, String>>,
        edit: impl FnOnce(&mut Self, Option<&Path>) -> Result<(), String>,
    ) -> Result<Self, String> {
        use bkpt_build::storage::SettingsLease;
        let _guard = settings_guard();
        let mut settings = Self::load(path)?;
        let Some(root) = root else {
            edit(&mut settings, None)?;
            return Self::persist(path, settings);
        };
        let root = Self::project_key(root);
        let folder = root.canonicalize().map_err(|e| e.to_string())?;
        let (file, mut doc, original) = tool_document(&folder)?;
        if let Some(expected) = expected {
            let versions = original.fingerprints();
            if let Some(key) = keys.iter().find(|key| versions.get(*key) != expected.get(*key)) {
                return Err(format!("The project tool {key} changed on disk. Reload Setup and review the new path before saving."));
            }
        }
        settings.project_tools.insert(root.clone(), original.clone());
        edit(&mut settings, Some(&root))?;
        let updated = settings.project_tools.remove(&root).unwrap_or_default();
        if updated != original {
            if updated == ProjectTools::default() {
                if let Some(section) = doc.get_mut("debug").and_then(|d| d.as_object_mut()) {
                    section.remove("tools");
                    if section.is_empty() { doc.as_object_mut().ok_or("Invalid project")?.remove("debug"); }
                }
            } else {
                doc["debug"]["tools"] = serde_json::to_value(&updated).map_err(|e| e.to_string())?;
            }
            let mut bytes = serde_json::to_vec_pretty(&doc).map_err(|e| e.to_string())?;
            bytes.push(b'\n');
            let lease = SettingsLease::acquire(&folder).map_err(|e| format!("{e:#}"))?;
            lease.replace(&file, &bytes).map_err(|e| format!("{e:#}"))?;
        }
        let mut current = updated.fingerprints();
        let trusted = settings.trusted_tools.entry(root.clone()).or_default();
        for key in keys {
            if let Some(hash) = current.remove(&key) { trusted.insert(key, hash); }
            else { trusted.remove(&key); }
        }
        if trusted.is_empty() { settings.trusted_tools.remove(&root); }
        settings.read_project(&root);
        Self::persist(path, settings)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        use std::io::Read;
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
        };
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > 1024 * 1024 {
            return Err("Application settings exceed 1 MiB".into());
        }
        serde_json::from_slice(&bytes).map_err(|e| format!("Cannot read {}: {e}", path.display()))
    }

    pub fn project_key(root: &Path) -> PathBuf {
        #[cfg(windows)]
        {
            let path = root.to_string_lossy().replace('/', "\\");
            if let Some(remote) = path.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{}", remote.to_lowercase()));
            }
            let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
            return PathBuf::from(path.to_lowercase());
        }
        #[cfg(not(windows))]
        root.to_path_buf()
    }

    pub fn for_project(self, root: Option<&Path>) -> Self {
        self.load_project_tools(root).apply_project_tools(root)
    }

    pub fn load_project_tools(mut self, root: Option<&Path>) -> Self {
        if let Some(root) = root { self.read_project(&Self::project_key(root)); }
        self
    }

    pub fn apply_project_tools(mut self, root: Option<&Path>) -> Self {
        let key = root.map(Self::project_key);
        let root = key.as_deref();
        if let Some(overrides) = root.and_then(|root| self.project_tools.get(root)) {
            for (key, path) in &overrides.paths {
                match key.as_str() {
                    "toolkitPath" => self.toolkit_path = Some(path.clone()),
                    "nativeDirectory" => self.tools.native_directory = Some(path.clone()),
                    "armGdb" => self.tools.arm_gdb = Some(path.clone()),
                    "riscvGdb" => self.tools.riscv_gdb = Some(path.clone()),
                    "jlinkDirectory" => self.tools.jlink_directory = Some(path.clone()),
                    "flashProgram" => self.flash_program = Some(path.clone()),
                    "viewalyzerPath" => self.viewalyzer_path = Some(path.clone()),
                    _ => {}
                }
            }
            for instance in &overrides.simulators {
                if let Some(existing) = self.simulators.iter_mut().find(|item| item.id == instance.id) {
                    *existing = instance.clone();
                } else {
                    self.simulators.push(instance.clone());
                }
            }
        }
        self
    }

    pub fn forget_project_trust(path: &Path, root: &Path) -> Result<(), String> {
        let _guard = settings_guard();
        let mut settings = Self::load(path)?;
        if settings.trusted_tools.remove(&Self::project_key(root)).is_some() {
            Self::persist(path, settings)?;
        }
        Ok(())
    }

    pub fn clear_project_tools(path: &Path, root: &Path) -> Result<(), String> {
        let key = Self::project_key(root);
        Self::save_scoped(path, Some(root), Vec::new(), None, |settings, _| {
            settings.project_tools.remove(&key);
            settings.trusted_tools.remove(&key);
            Ok(())
        }).map(|_| ())
    }

    pub fn save_build_tool(path: &Path, key: &str, value: &str) -> Result<(), String> {
        let _guard = settings_guard();
        let mut settings = Self::load(path)?;
        if value.is_empty() {
            settings.build_tools.remove(key);
        } else {
            if !Path::new(value).is_absolute() || !Path::new(value).is_file() {
                return Err("Choose an installed executable before saving an IDE default.".into());
            }
            settings.build_tools.insert(key.to_owned(), value.to_owned());
        }
        Self::persist(path, settings).map(|_| ())
    }

    /// Validate the executable without launching it, then replace only this preference.
    pub fn save_toolkit(path: &Path, value: &str) -> Result<Self, String> {
        Self::save_paths(path, value, Self::load(path)?.tools)
    }

    pub fn save_paths(
        path: &Path,
        value: &str,
        tools: crate::toolchain::ToolPaths,
    ) -> Result<Self, String> {
        Self::save_preferences(path, value, tools, Self::load(path)?.record_sessions)
    }

    pub fn save_preferences(
        path: &Path,
        value: &str,
        tools: crate::toolchain::ToolPaths,
        record_sessions: bool,
    ) -> Result<Self, String> {
        Self::save_recording_preferences(
            path,
            value,
            tools,
            record_sessions,
            Self::load(path)?.record_full_stack_frames,
        )
    }

    pub fn save_recording_preferences(
        path: &Path,
        value: &str,
        tools: crate::toolchain::ToolPaths,
        record_sessions: bool,
        record_full_stack_frames: bool,
    ) -> Result<Self, String> {
        let _serialised = settings_guard();
        let toolkit_path = Self::validate_paths(value, &tools)?;
        let mut settings = Self::load(path)?;
        settings.toolkit_path = toolkit_path;
        settings.tools = tools;
        settings.record_sessions = record_sessions;
        settings.record_full_stack_frames = record_full_stack_frames;
        Self::persist(path, settings)
    }

    fn validate_paths(value: &str, tools: &crate::toolchain::ToolPaths) -> Result<Option<PathBuf>, String> {
        let value = value.trim();
        let toolkit_path = if value.is_empty() {
            None
        } else {
            if !Path::new(value).is_absolute() {
                return Err(
                    "Choose the full path to the Toolkit executable (bkpt or bkpt.exe)".into(),
                );
            }
            let _resolved = crate::config::executable(value, Path::new("")).map_err(|_| {
                format!(
                    "Cannot use {value}. Choose an existing Toolkit executable (bkpt or bkpt.exe)."
                )
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if std::fs::metadata(&_resolved)
                    .map_err(|e| e.to_string())?
                    .permissions()
                    .mode()
                    & 0o111
                    == 0
                {
                    return Err("The selected Toolkit file is not executable".into());
                }
            }
            // Keep the selected path: an installation symlink may follow upgrades.
            Some(PathBuf::from(value))
        };

        for (directory, field, wanted) in [
            (
                &tools.native_directory,
                "Toolkit tools folder",
                "the folder that holds bkpt-probe-host and bkpt-capture, or leave it blank to find them beside the Toolkit",
            ),
            (
                &tools.jlink_directory,
                "SEGGER J-Link installation",
                "the J-Link installation folder, or leave it blank for automatic discovery",
            ),
        ] {
            let Some(directory) = directory else { continue };
            if !directory.is_absolute() || !directory.is_dir() {
                let problem = if directory.is_file() { "is a file, not a folder" } else { "is not an existing folder" };
                return Err(format!("{field}: {} {problem}. Choose {wanted}.", directory.display()));
            }
        }
        for (executable, field) in [(&tools.arm_gdb, "Arm GDB executable"), (&tools.riscv_gdb, "RISC-V GDB executable")] {
            let Some(executable) = executable else { continue };
            if !executable.is_absolute() {
                return Err(format!("{field}: choose the full path to the GDB executable, or leave it blank for automatic discovery."));
            }
            crate::config::executable(&executable.to_string_lossy(), Path::new(""))
                .map_err(|error| format!("{field}: {error}"))?;
        }
        Ok(toolkit_path)
    }

    pub fn save_scoped_paths(
        path: &Path, root: Option<&Path>, changes: Vec<(&str, bool, Option<PathBuf>)>,
    ) -> Result<Self, String> {
        Self::save_reviewed_paths(path, root, changes, None)
    }

    pub fn save_reviewed_paths(
        path: &Path, root: Option<&Path>, changes: Vec<(&str, bool, Option<PathBuf>)>,
        expected: Option<&BTreeMap<String, String>>,
    ) -> Result<Self, String> {
        if changes.is_empty() { return Self::load(path); }
        // Setting an IDE default cannot grant trust to (or remove) a project
        // override that was not visible to the person making this edit.
        let mut keys = Vec::new();
        for &(key, project, _) in &changes {
            if project || expected.is_none() { keys.push(key.to_owned()); }
        }
        let root = root.filter(|_| !keys.is_empty());
        Self::save_scoped(path, root, keys, expected, |settings, root| {
            for (key, project, value) in changes {
                let mut tools = crate::toolchain::ToolPaths::default();
                let target = match key {
                    "flashProgram" => {
                        if value.as_ref().is_some_and(|path| !path.is_absolute() || !path.is_file()) {
                            return Err("Choose the full path to an installed flash programmer or script interpreter.".into());
                        }
                        &mut settings.flash_program
                    }
                    "toolkitPath" => &mut settings.toolkit_path,
                    "armGdb" => { tools.arm_gdb = value.clone(); &mut settings.tools.arm_gdb }
                    "riscvGdb" => { tools.riscv_gdb = value.clone(); &mut settings.tools.riscv_gdb }
                    "nativeDirectory" => { tools.native_directory = value.clone(); &mut settings.tools.native_directory }
                    "jlinkDirectory" => { tools.jlink_directory = value.clone(); &mut settings.tools.jlink_directory }
                    _ => return Err(format!("Unknown tool {key}")),
                };
                let toolkit = value.as_deref().filter(|_| key == "toolkitPath").and_then(Path::to_str).unwrap_or_default();
                Self::validate_paths(toolkit, &tools)?;
                if project {
                    let paths = &mut settings.project_tools.entry(root.ok_or("Open a project first")?.into()).or_default().paths;
                    if let Some(value) = value { paths.insert(key.to_owned(), value); }
                    else { paths.remove(key); }
                } else {
                    if let Some(overrides) = root.filter(|_| expected.is_none()).and_then(|root| settings.project_tools.get_mut(root)) {
                        overrides.paths.remove(key);
                    }
                    *target = value;
                }
            }
            Ok(())
        })
    }

    pub fn set_view_section_collapsed(path: &Path, section: &str, collapsed: bool) -> Result<(), String> {
        let _guard = settings_guard();
        let mut settings = Self::load(path)?;
        if collapsed {
            settings.collapsed_view_sections.insert(section.to_owned());
        } else {
            settings.collapsed_view_sections.remove(section);
        }
        Self::persist(path, settings).map(|_| ())
    }

    /// Persist toolbar visibility independently of tool discovery.
    pub fn set_viewalyzer_enabled(path: &Path, enabled: bool) -> Result<Self, String> {
        let _serialised = settings_guard();
        let mut settings = Self::load(path)?;
        settings.viewalyzer_enabled = enabled;
        Self::persist(path, settings)
    }

    /// Store a machine-local installation after the version probe identifies it.
    pub async fn configure_viewalyzer(path: &Path, value: &str) -> Result<(Self, Option<String>), String> {
        Self::configure_scoped_viewalyzer(path, None, false, value, None).await
    }

    pub async fn configure_scoped_viewalyzer(path: &Path, root: Option<&Path>, project: bool, value: &str, expected: Option<&BTreeMap<String, String>>) -> Result<(Self, Option<String>), String> {
        let value = value.trim();
        let (selected, version) = if value.is_empty() {
            (None, None)
        } else {
            let selected = Path::new(value);
            if !selected.is_absolute() {
                return Err("Choose the full path to the ViewAlyzer executable".into());
            }
            let executable = crate::config::executable(value, Path::new(""))?;
            let version = crate::viewalyzer::version(&executable).await?;
            #[cfg(windows)]
            let selected = if selected.extension().is_none() { selected.with_extension("exe") } else { selected.to_owned() };
            (Some(selected.to_owned()), Some(version))
        };
        let root = root.filter(|_| project || expected.is_none());
        let keys = vec!["viewalyzerPath".to_owned()];
        Self::save_scoped(path, root, keys, expected, |settings, root| {
            if let Some(overrides) = root.and_then(|root| settings.project_tools.get_mut(root)) {
                overrides.paths.remove("viewalyzerPath");
            }
            if project {
                if let Some(selected) = selected {
                    settings.project_tools.entry(root.ok_or("Open a project first")?.into()).or_default().paths.insert("viewalyzerPath".into(), selected);
                }
            } else {
                settings.viewalyzer_path = selected;
            }
            Ok(())
        }).map(|settings| (settings, version))
    }

    pub fn save_simulator(
        path: &Path, root: Option<&Path>, project: bool, id: &str, instance: Option<SimulatorInstance>,
    ) -> Result<Self, String> {
        Self::save_reviewed_simulator(path, root, project, id, instance, None)
    }

    pub fn save_reviewed_simulator(
        path: &Path, root: Option<&Path>, project: bool, id: &str, mut instance: Option<SimulatorInstance>,
        expected: Option<&BTreeMap<String, String>>,
    ) -> Result<Self, String> {
        if let Some(instance) = instance.as_mut() {
            instance.validate()?;
            instance.executable = instance.resolved_executable()?;
            if instance.id != id { return Err("Simulator identity changed".into()); }
        }
        let root = root.filter(|_| project || expected.is_none());
        let keys = vec![format!("sim/{id}")];
        Self::save_scoped(path, root, keys, expected, |settings, root| {
            if let Some(overrides) = root.and_then(|root| settings.project_tools.get_mut(root)) {
                overrides.simulators.retain(|item| item.id != id);
            }
            let list = if project {
                &mut settings.project_tools.entry(root.ok_or("Open a project first")?.into()).or_default().simulators
            } else {
                &mut settings.simulators
            };
            if let Some(instance) = instance {
                if let Some(existing) = list.iter_mut().find(|item| item.id == id) {
                    *existing = instance;
                } else { list.push(instance); }
            } else { list.retain(|item| item.id != id); }
            Ok(())
        })
    }

    /// Replace the registered simulators only. Each is checked here, once, so a
    /// project that names a registration can rely on it.
    pub fn save_simulators(path: &Path, mut simulators: Vec<SimulatorInstance>) -> Result<Self, String> {
        let _serialised = settings_guard();
        let mut settings = Self::load(path)?;
        let mut seen = std::collections::BTreeSet::new();
        for simulator in &mut simulators {
            if !seen.insert(simulator.id.clone()) {
                return Err(format!("Two simulators share the id '{}'", simulator.id));
            }
            // Only a new or changed registration is checked now, so one whose
            // executable went missing, or that predates a stricter rule, can
            // still be removed or kept as is.
            if !settings.simulators.contains(simulator) {
                simulator.validate()?;
                simulator.executable = simulator.resolved_executable()?;
            }
        }
        settings.simulators = simulators;
        Self::persist(path, settings)
    }

    pub fn save_recording_options(
        path: &Path,
        enabled: bool,
        frames: bool,
        tasks: bool,
        instruction_trace: bool,
    ) -> Result<Self, String> {
        let _serialised = settings_guard();
        let mut settings = Self::load(path)?;
        settings.record_sessions = enabled;
        settings.record_full_stack_frames = frames;
        settings.record_rtos_tasks = tasks;
        settings.record_instruction_trace = instruction_trace;
        Self::persist(path, settings)
    }

    pub fn save_viewalyzer_timeline(path:&Path,options:serde_json::Value)->Result<(),String>{
        let _guard=settings_guard();
        let mut settings=Self::load(path)?;
        settings.extra.insert("viewalyzerTimeline".into(),options);
        Self::persist(path,settings).map(|_|())
    }
    fn persist(path: &Path, mut settings: Self) -> Result<Self, String> {
        settings.project_tools.retain(|_, tools| !tools.paths.is_empty() || !tools.simulators.is_empty());
        let parent = path
            .parent()
            .ok_or("Application settings need a directory")?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let bytes = serde_json::to_vec_pretty(&settings).map_err(|e| e.to_string())?;
        if bytes.len() > 1024 * 1024 { return Err("Application settings exceed 1 MiB".into()); }
        let temporary = parent.join(format!(
            ".settings-{}-{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let result =
            std::fs::write(&temporary, bytes).and_then(|_| std::fs::rename(&temporary, path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result.map_err(|e| format!("Cannot save {}: {e}", path.display()))?;
        Ok(settings)
    }
}

pub fn user_settings_path(app: &str, override_env: &str) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(override_env).filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path).join("settings.json"));
    }
    let root = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|p| PathBuf::from(p).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
    }?;
    Some(root.join(app).join("settings.json"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn viewalyzer_visibility_is_independent_of_the_installed_executable() {
        let path = std::env::temp_dir().join(format!("bkpt-va-visibility-{}.json", std::process::id()));
        std::fs::write(&path, br#"{"viewalyzerPath":"viewalyzer","otherPlugin":3}"#).unwrap();
        assert!(!super::AppSettings::load(&path).unwrap().viewalyzer_enabled);
        for enabled in [true, false] {
            super::AppSettings::set_viewalyzer_enabled(&path, enabled).unwrap();
            let saved = super::AppSettings::load(&path).unwrap();
            assert_eq!(saved.viewalyzer_enabled, enabled);
            assert_eq!(saved.viewalyzer_path.as_deref(), Some(std::path::Path::new("viewalyzer")));
            assert_eq!(saved.extra["otherPlugin"], 3);
        }
        std::fs::remove_file(path).unwrap();
    }

    use super::*;
    #[test]
    fn project_tools_reject_stale_edits_and_ide_saves_leave_projects_alone() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("ide.json");
        let project = folder.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let exe = std::env::current_exe().unwrap();
        let changes = vec![("armGdb", false, Some(exe.clone()))];
        AppSettings::save_scoped_paths(&file, Some(&project), changes).unwrap();
        assert!(!project.join(".bkpt").exists());
        let first = AppSettings::load(&file).unwrap().for_project(Some(&project));
        AppSettings::save_scoped_paths(&file, Some(&project), vec![("armGdb", true, Some(exe.clone()))]).unwrap();
        let path = bkpt_build::settings::path(&project);
        let before = std::fs::read(&path).unwrap();
        let result = AppSettings::save_reviewed_paths(&file, Some(&project), vec![("armGdb", true, None)], Some(&first.project_tool_versions));
        assert!(result.unwrap_err().contains("changed on disk"));
        assert_eq!(before, std::fs::read(&path).unwrap());
        let second = folder.path().join("other.json");
        let other = AppSettings::default().for_project(Some(&project));
        AppSettings::save_reviewed_paths(&second, Some(&project), vec![("armGdb", false, Some(exe))], Some(&other.project_tool_versions)).unwrap();
        assert_eq!(before, std::fs::read(&path).unwrap());
        assert!(AppSettings::load(&second).unwrap().trusted_tools.is_empty());
    }

    #[test]
    fn project_tools_are_independent_and_clear_back_to_defaults() {
        let file = std::env::temp_dir().join(format!("bkpt-scopes-{}.json", std::process::id()));
        let exe = std::env::current_exe().unwrap();
        let folder = exe.parent().unwrap().to_path_buf();
        let project_dir = tempfile::tempdir().unwrap();
        let project = project_dir.path().to_owned();
        let other = project_dir.path().join("other");
        let global = AppSettings::save_scoped_paths(&file, Some(&project), vec![
            ("jlinkDirectory", false, Some(folder.clone())),
            ("armGdb", true, Some(exe.clone())),
            ("flashProgram", true, Some(exe.clone())),
        ]).unwrap();
        let document: serde_json::Value = serde_json::from_slice(&std::fs::read(bkpt_build::settings::path(&project)).unwrap()).unwrap();
        assert_eq!(document["debug"]["tools"]["paths"]["armGdb"], serde_json::json!(exe));
        let ide: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(ide.get("projectTools").is_none());
        let untrusted = AppSettings::default().for_project(Some(&project));
        assert!(untrusted.tools.arm_gdb.is_none() && untrusted.tool_notice.is_some());
        assert_eq!(global.clone().for_project(Some(&project)).tools.arm_gdb, Some(exe.clone()));
        assert_eq!(global.clone().for_project(Some(&project)).flash_program, Some(exe.clone()));
        assert_eq!(global.clone().for_project(Some(&other)).flash_program, None);
        assert_eq!(global.for_project(Some(&other)).tools.arm_gdb, None);
        let simulator = SimulatorInstance { id: "sim".into(), provider: "example".into(), label: "Default".into(),
            executable: exe.clone(), ..Default::default() };
        AppSettings::save_simulator(&file, None, false, "sim", Some(simulator.clone())).unwrap();
        let mut custom = simulator.clone();
        custom.label = "Project".into();
        let settings = AppSettings::save_simulator(&file, Some(&project), true, "sim", Some(custom.clone())).unwrap();
        assert_eq!(settings.clone().for_project(Some(&project)).simulators, vec![custom]);
        assert_eq!(settings.for_project(Some(&other)).simulators, vec![simulator.clone()]);
        let restored = AppSettings::save_simulator(&file, Some(&project), true, "sim", None).unwrap();
        assert_eq!(restored.for_project(Some(&project)).simulators, vec![simulator.clone()]);
        let promoted = AppSettings::save_scoped_paths(&file, Some(&project), vec![("armGdb", false, Some(exe.clone()))]).unwrap();
        assert_eq!(promoted.for_project(Some(&other)).tools.arm_gdb, Some(exe.clone()));
        AppSettings::save_scoped_paths(&file, Some(&project), vec![("jlinkDirectory", true, Some(std::env::temp_dir()))]).unwrap();
        let restored = AppSettings::save_scoped_paths(&file, Some(&project), vec![("jlinkDirectory", true, None)]).unwrap();
        assert_eq!(restored.for_project(Some(&project)).tools.jlink_directory, Some(folder));
        AppSettings::clear_project_tools(&file, &project).unwrap();
        let saved = AppSettings::load(&file).unwrap();
        assert!(saved.project_tools.is_empty());
        assert_eq!(saved.simulators, vec![simulator]);
        assert_eq!(saved.tools.arm_gdb, Some(exe));
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn recording_defaults_off_and_survives_other_preference_changes() {
        let root =
            std::env::temp_dir().join(format!("bkpt-record-settings-{}", std::process::id()));
        let file = root.join("settings.json");
        assert!(!AppSettings::load(&file).unwrap().record_sessions);
        let saved = AppSettings::save_preferences(&file, "", Default::default(), true).unwrap();
        assert!(saved.record_sessions);
        assert!(
            AppSettings::save_toolkit(&file, "")
                .unwrap()
                .record_sessions
        );
        assert!(
            AppSettings::save_paths(&file, "", Default::default())
                .unwrap()
                .record_sessions
        );
        assert!(
            !AppSettings::save_preferences(&file, "", Default::default(), false)
                .unwrap()
                .record_sessions
        );
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
    #[test]
    fn toggling_menu_sections_preserves_other_app_preferences() {
        let file = std::env::temp_dir().join(format!("bkpt-menu-sections-{}.json", std::process::id()));
        std::fs::write(&file, br#"{"futureSetting":7,"viewalyzerEnabled":true}"#).unwrap();
        for (section, collapsed) in [("trace", true), ("layout", true), ("trace", false)] {
            AppSettings::set_view_section_collapsed(&file, section, collapsed).unwrap();
        }
        let saved = AppSettings::load(&file).unwrap();
        assert_eq!(saved.collapsed_view_sections.into_iter().collect::<Vec<_>>(), ["layout"]);
        assert!(saved.viewalyzer_enabled);
        assert_eq!(saved.extra["futureSetting"], 7);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn app_preferences_survive_relaunch_and_override_workspace_tools() {
        let root = std::env::temp_dir().join(format!(
            "bkpt-app-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("settings.json");
        std::fs::write(&file, br#"{"unrelated":{"kept":true}}"#).unwrap();
        let executable = std::env::current_exe().unwrap();
        AppSettings::save_toolkit(&file, executable.to_str().unwrap()).unwrap();
        let loaded = AppSettings::load(&file).unwrap();
        for project in [root.join("project one"), root.join("project two")] {
            let mut setup = crate::config::Setup::draft(project);
            setup.local.hardware.engine = "missing-workspace-tool".into();
            setup.app_toolkit = loaded.toolkit_path.clone();
            assert_eq!(setup.engine().unwrap(), executable.canonicalize().unwrap());
        }
        assert_eq!(loaded.extra["unrelated"]["kept"], true);
        let tools = crate::toolchain::ToolPaths {
            native_directory: executable.parent().map(Path::to_owned),
            arm_gdb: Some(executable.clone()),
            riscv_gdb: Some(executable.clone()),
            jlink_directory: None,
        };
        AppSettings::save_paths(&file, executable.to_str().unwrap(), tools.clone()).unwrap();
        assert_eq!(AppSettings::load(&file).unwrap().tools, tools);
        AppSettings::save_toolkit(&file, executable.to_str().unwrap()).unwrap();
        assert_eq!(
            AppSettings::load(&file).unwrap().tools,
            tools,
            "Changing Toolkit preserves tool preferences"
        );
        let before = std::fs::read(&file).unwrap();
        assert!(AppSettings::save_toolkit(&file, "relative/bkpt").is_err());
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert!(
            AppSettings::save_toolkit(&file, "")
                .unwrap()
                .toolkit_path
                .is_none()
        );
        assert_eq!(
            AppSettings::load(&file).unwrap().extra["unrelated"]["kept"],
            true
        );
        std::fs::write(&file, "{malformed").unwrap();
        assert!(AppSettings::save_toolkit(&file, executable.to_str().unwrap()).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{malformed");
        std::fs::remove_dir_all(root).unwrap();
    }
}
