// SPDX-License-Identifier: GPL-3.0-or-later
//! Host-independent configuration; machine bindings never belong in shared intent.
use bkpt_debug_model::config::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalBindings {
    pub schema_version: u32,
    /// Selecting a build configuration can hide other roles. A lone visible
    /// role then needs an explicit binding to a single-endpoint probe.
    #[serde(skip)]
    pub has_inactive_cores: bool,
    #[serde(default)]
    pub cores: BTreeMap<CoreRole, CoreBinding>,
    #[serde(default)]
    pub hardware: Hardware,
    #[serde(flatten)]
    pub extra: Extra,
}
impl Default for LocalBindings {
    fn default() -> Self {
        Self {
            schema_version: 1,
            has_inactive_cores: false,
            cores: BTreeMap::new(),
            hardware: Hardware::default(),
            extra: Extra::new(),
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreBinding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub svd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpuid: Option<u32>,
    #[serde(default)]
    pub image_paths: BTreeMap<ImageId, String>,
    #[serde(flatten)]
    pub extra: Extra,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Hardware {
    /// Toolkit architecture/backend identifiers, not an IDE-owned architecture enum.
    pub architecture: String,
    pub board: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub engine: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub gdb: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub gdbserver: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub probe_tool: String,
    pub probe_kind: String,
    /// The registered simulator's id when `probe_kind` is `simulator`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub simulator: String,
    /// That simulator's launch options by id, as its provider declares them;
    /// an option not named here takes the provider's default. Always written,
    /// and it replaces rather than merges over older settings layers, so a
    /// removed choice cannot come back from one.
    pub simulator_options: BTreeMap<String, bool>,
    pub serial: String,
    pub device: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub jlink_dir: String,
    pub speed_khz: Option<u32>,
    pub leave_halted: bool,
    #[serde(flatten)]
    pub extra: Extra,
}
impl Default for Hardware {
    fn default() -> Self {
        Self {
            architecture: String::new(),
            board: String::new(),
            engine: String::new(),
            gdb: String::new(),
            gdbserver: String::new(),
            probe_tool: String::new(),
            probe_kind: "stlink".into(),
            simulator: String::new(),
            simulator_options: BTreeMap::new(),
            serial: String::new(),
            device: String::new(),
            jlink_dir: String::new(),
            speed_khz: None,
            leave_halted: true,
            extra: Extra::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    pub launch_artifacts: Option<crate::launch::LaunchArtifacts>,
    /// Host preference, never serialized into workspace bindings.
    pub app_toolkit: Option<PathBuf>,
    pub app_tools: crate::toolchain::ToolPaths,
    /// From the running Toolkit. The debug worker keeps it current.
    pub probes: crate::target_selection::ProbeFacts,
    /// Simulators registered on this computer; a host preference like `app_tools`.
    pub app_simulators: Vec<crate::app_settings::SimulatorInstance>,
    pub record_sessions: bool,
    pub record_full_stack_frames: bool,
    pub record_rtos_tasks: bool,
    pub record_instruction_trace: bool,
    pub root: PathBuf,
    pub session: SessionConfig,
    pub local: LocalBindings,
}
impl Setup {
    /// A configuration draft only. These paths are never treated as built images.
    pub fn draft(root: PathBuf) -> Self {
        Self {
            launch_artifacts: None,
            app_toolkit: None,
            app_tools: Default::default(),
            probes: Default::default(),
            app_simulators: Vec::new(),
            record_sessions: false,
            record_full_stack_frames: false,
            record_rtos_tasks: false,
            record_instruction_trace: false,
            root,
            local: LocalBindings::default(),
            session: SessionConfig {
                schema_version: 1,
                cores: vec![bkpt_debug_model::config::CoreConfig {
                    role: "application".into(),
                    label: "Application".into(),
                    primary_image: "app".into(),
                    run_to: None,
                    images: vec![bkpt_debug_model::config::ImageConfig {
                        id: "app".into(),
                        elf: "build/app.elf".into(),
                        extra: Extra::new(),
                    }],
                    extra: Extra::new(),
                }],
                breakpoints: vec![],
                simulator: None,
                extra: Extra::new(),
            },
        }
    }
    pub fn effective_config(&self) -> Result<SessionConfig, String> {
        let mut config = self.bound_config()?;
        if let Some(artifacts) = &self.launch_artifacts {
            artifacts.overlay(&mut config)?;
        }
        config.validate()?;
        Ok(config)
    }

    /// Flash commands can refer to a subset of the session's images.
    pub(crate) fn bound_config(&self) -> Result<SessionConfig, String> {
        validate_bindings(&self.session, &self.local)?;
        let mut config = self.session.clone();
        for core in &mut config.cores {
            for image in &mut core.images {
                if let Some(path) = self.local.cores.get(&core.role).and_then(|binding| binding.image_paths.get(&image.id)) {
                    image.elf.clone_from(path);
                    // An explicitly cleared local binding also masks a staged build on this machine.
                    if path == &format!("bkpt-build:{}/{}", core.role.0, image.id.0) {
                        image.extra.insert("bkptManualWithBuild".into(), true.into());
                    }
                } else if image.extra.get("bkptBuildManaged").and_then(serde_json::Value::as_bool) == Some(true) {
                    // A shared drive can still contain another OS's output and source mappings.
                    image.elf = format!("bkpt-build:{}/{}", core.role.0, image.id.0);
                }
            }
        }
        Ok(config)
    }
    /// Project a session choice without deleting the project's other cores or images.
    pub fn for_core(&self, role: Option<&CoreRole>) -> Result<Self, String> {
        self.effective_config()?;
        let mut selected = self.clone();
        if let Some(role) = role {
            if self.session.core(role).is_none() {
                return Err("The selected core is no longer configured".into());
            }
            // Projecting away the other roles must not make an ambiguous
            // J-Link binding look like a single-role project.
            if let Some(reason) = self.jlink_endpoint_blocker(Some(role)) {
                return Err(reason.into());
            }
            selected.session.cores.retain(|c| &c.role == role);
            selected.local.cores.retain(|r, _| r == role);
            for breakpoint in &mut selected.session.breakpoints {
                breakpoint.targets.retain(|t| &t.core_role == role);
            }
            selected
                .session
                .breakpoints
                .retain(|b| !b.targets.is_empty());
        }
        // Older single-core projects may have no local endpoint yet.
        if role.is_some() || self.uses_jlink_library() {
            selected.bind_default_endpoint();
        }
        selected.effective_config()?;
        Ok(selected)
    }
    pub fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }
    /// Whether debug sessions drain the firmware's ViewAlyzer recorder ring
    /// (`debug.session.recorder.enabled`; on unless the project turns it off).
    pub fn recorder_enabled(&self) -> bool {
        self.session
            .extra
            .get("recorder")
            .and_then(|r| r.get("enabled"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true)
    }
    pub fn set_recorder_enabled(&mut self, enabled: bool) {
        let entry = self.session.extra.entry("recorder".to_owned()).or_insert_with(|| serde_json::json!({}));
        if !entry.is_object() {
            *entry = serde_json::json!({});
        }
        entry["enabled"] = serde_json::Value::Bool(enabled);
    }
    pub fn svd(&self, role: &CoreRole) -> Option<PathBuf> {
        self.local.cores.get(role)?.svd.as_deref().map(|p| self.path(p))
    }
    pub fn engine(&self) -> Result<PathBuf, String> {
        self.toolkit_location().map(|location| location.path)
    }

    pub fn toolkit_location(&self) -> Result<ToolkitLocation, String> {
        ToolkitLocation::resolve(Some(&self.root), self.app_toolkit.as_deref(), &self.local.hardware.engine)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolkitLocation {
    pub path: PathBuf,
    pub bundled: bool,
}

impl ToolkitLocation {
    pub fn without_project(override_path: Option<&Path>) -> Result<Self, String> {
        Self::resolve(None, override_path, "")
    }

    fn resolve(root: Option<&Path>, selected: Option<&Path>, explicit: &str) -> Result<Self, String> {
        if root.is_some_and(|root| !root.is_absolute()) {
            return Err("Debug workspace needs an absolute project directory".into());
        }
        let resolve = |value: &str| {
            if root.is_none() && !Path::new(value).is_absolute() {
                return Err("Choose an absolute Toolkit path when no project is open".to_string());
            }
            executable(value, root.unwrap_or_else(|| Path::new("")))
        };
        let external = |path| Self { path, bundled: false };
        if let Some(path) = selected {
            return resolve(path.to_str().ok_or("Toolkit path is not valid text")?)
                .map(external)
                .map_err(|_| format!("Cannot use Toolkit at {}. Review the override in Setup > Tools > BKPT Tools.", path.display()));
        }
        if !explicit.is_empty() {
            return resolve(explicit).map(external).map_err(|error| format!("{error} (project Toolkit override). Update the project debug configuration or select a BKPT override in Setup > Tools > BKPT Tools."));
        }
        if let Ok(value) = std::env::var("BKPT_TOOLKIT") {
            return resolve(&value).map(external).map_err(|error| format!("{error} (BKPT_TOOLKIT). Update the environment or select a BKPT override in Setup > Tools > BKPT Tools."));
        }
        if let Ok(app) = std::env::current_exe() {
            if let Some(location) = Self::in_installation(&app)? {
                return Ok(location);
            }
        }
        // Automatic discovery must not execute a same-named file in the source project.
        if let Some(path) = std::env::var_os("PATH") {
            for directory in std::env::split_paths(&path).filter(|path| path.is_absolute()) {
                if let Ok(toolkit) = resolve(&directory.join("bkpt").to_string_lossy()) {
                    return Ok(external(toolkit));
                }
            }
        }
        Err("BKPT Toolkit was not found. Install the Toolkit component, or select a separate installation under Setup > Tools > BKPT Tools > Override Toolkit paths.".into())
    }

    pub fn in_installation(app: &Path) -> Result<Option<Self>, String> {
        let Some(parent) = app.parent() else { return Ok(None) };
        // An adjacent executable is a legacy fallback. Its directory may also
        // contain unrelated programs and must not take precedence in shells.
        for (directory, bundled) in [
            (parent.join("resources/bins"), true),
            (parent.join("../Resources/bins"), true),
            (parent.to_owned(), false),
        ] {
            let candidate = directory.join(format!("bkpt{}", std::env::consts::EXE_SUFFIX));
            if candidate.is_file() {
                let path = std::fs::canonicalize(candidate).map_err(|error| error.to_string())?;
                return Ok(Some(Self { path, bundled }));
            }
        }
        Ok(None)
    }
}

pub fn bundled_toolkit(app: &Path) -> Result<Option<PathBuf>, String> {
    Ok(ToolkitLocation::in_installation(app)?.map(|location| location.path))
}

pub fn validate_bindings(config: &SessionConfig, local: &LocalBindings) -> Result<(), String> {
    config.validate()?;
    if local.schema_version != 1 {
        return Err("Unsupported local debug bindings version".into());
    }
    let valid =
        |s: &str| !s.trim().is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control);
    let mut endpoints = BTreeSet::new();
    for (role, binding) in &local.cores {
        if binding.svd.as_ref().is_some_and(|path| !valid(path)) {
            return Err("SVD path must be a nonempty local path of at most 4096 characters".into());
        }
        let core = config
            .core(role)
            .ok_or("Local binding refers to an unknown core role")?;
        if binding
            .endpoint
            .as_ref()
            .is_some_and(|id| !valid(id) || !endpoints.insert(id))
        {
            return Err("Local endpoint bindings must be nonempty and unique".into());
        }
        for (id, path) in &binding.image_paths {
            if !core.images.iter().any(|i| &i.id == id) || !valid(path) {
                return Err(
                    "Local artifact override refers to an unknown image or invalid path".into(),
                );
            }
        }
    }
    let h = &local.hardware;
    if [
        &h.engine,
        &h.gdb,
        &h.gdbserver,
        &h.probe_tool,
        &h.serial,
        &h.device,
        &h.jlink_dir,
        &h.architecture,
        &h.board,
    ]
    .iter()
    .any(|s| !s.is_empty() && !valid(s))
        || h.speed_khz == Some(0)
        || !valid(&h.probe_kind)
    {
        return Err("Invalid hardware binding; check probe type, paths, serial and speed".into());
    }
    Ok(())
}

pub fn executable(value: &str, root: &Path) -> Result<PathBuf, String> {
    let name = Path::new(value);
    if value.trim().is_empty()
        || value.chars().any(char::is_control)
        || name
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
    {
        return Err("Choose a real executable, not a shell command".into());
    }
    let mut candidates = vec![root.join(name)];
    if name.components().count() == 1 {
        if let Some(path) = std::env::var_os("PATH") {
            candidates.extend(std::env::split_paths(&path).map(|p| p.join(name)));
        }
    }
    for path in candidates {
        #[cfg(windows)]
        let path = if path.extension().is_none() {
            path.with_extension("exe")
        } else {
            path
        };
        if path.is_file() {
            return std::fs::canonicalize(path).map_err(|e| e.to_string());
        }
    }
    Err(format!(
        "Executable not found: {value}"
    ))
}

/// Bounded background inventory, following Studio's workspace ELF picker. An
/// inventory is not an image-to-core assignment, especially in multicore builds.
pub fn discover_images(root: &Path) -> Vec<PathBuf> {
    use std::io::Read as _;
    let mut pending = vec![(root.to_owned(), 0)];
    let mut images = Vec::new();
    let mut visited = 0;
    while let Some((directory, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else { continue; };
        for entry in entries.filter_map(Result::ok) {
            visited += 1;
            if visited > 12_000 || images.len() >= 100 { images.sort(); return images; }
            let Ok(kind) = entry.file_type() else { continue; };
            let path = entry.path();
            if kind.is_dir() && depth < 6 {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with('.') && !matches!(name.as_str(), "node_modules" | "target" | "vendor" | "Drivers" | "CMakeFiles") {
                    pending.push((path, depth + 1));
                }
            } else if kind.is_file() && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("elf") || extension.eq_ignore_ascii_case("axf")) {
                let mut magic = [0; 4];
                if std::fs::File::open(&path).and_then(|mut file| file.read_exact(&mut magic)).is_ok() && &magic == b"\x7fELF" {
                    images.push(path);
                }
            }
        }
    }
    images.sort();
    images
}

#[cfg(test)]
mod bundled_tests {
    use super::*;

    #[test]
    fn automatic_discovery_never_selects_a_project_local_binary() {
        const CHILD_ROOT: &str = "BKPT_TEST_AUTOMATIC_PATHS_ROOT";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = PathBuf::from(root);
            // A dev build stages the Toolkit beside this test binary; that copy may be
            // found. The project's own copy never is.
            match Setup::draft(root.clone()).engine() {
                Ok(engine) => assert!(!engine.starts_with(&root), "{}", engine.display()),
                Err(error) => assert!(error.contains("Setup > Tools > BKPT Tools"), "{error}"),
            }
            return;
        }
        let root = std::env::temp_dir().join(format!("bkpt-project-local-tool-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(format!("bkpt{}", std::env::consts::EXE_SUFFIX)), b"untrusted project fixture; never executed").unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        #[cfg(windows)] {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let result = command.args(["--exact", "config::bundled_tests::automatic_discovery_never_selects_a_project_local_binary", "--nocapture"])
            .env(CHILD_ROOT, &root)
            .env_remove("BKPT_TOOLKIT")
            .env("PATH", "")
            .output().unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(result.status.success(), "{}\n{}", String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"), "The child must execute the regression test, not merely exit successfully");
    }

    #[test]
    fn toolkit_is_found_in_each_packaged_layout_without_a_saved_path() {
        let root = std::env::temp_dir().join(format!("bkpt-bundled-layouts-{}", std::process::id()));
        for (layout, application, tools) in [
            ("adjacent", "app", ""),
            ("windows-linux", "app", "resources/bins"),
            ("macos", "Contents/MacOS/app", "Contents/Resources/bins"),
        ] {
            let installation = root.join(layout).join("installation with spaces");
            let application = installation.join(application);
            std::fs::create_dir_all(application.parent().unwrap()).unwrap();
            let tools = installation.join(tools);
            std::fs::create_dir_all(&tools).unwrap();
            assert_eq!(bundled_toolkit(&application).unwrap(), None);
            let toolkit = tools.join(format!("bkpt{}", std::env::consts::EXE_SUFFIX));
            std::fs::write(&toolkit, b"bundle fixture; never executed").unwrap();
            assert_eq!(bundled_toolkit(&application).unwrap(), Some(toolkit.canonicalize().unwrap()));
            let location = ToolkitLocation::in_installation(&application).unwrap().unwrap();
            assert_eq!(location.bundled, layout != "adjacent");
            let selected = ToolkitLocation::without_project(Some(&toolkit)).unwrap();
            assert_eq!(selected.path, location.path);
            assert!(!selected.bundled);
            assert!(ToolkitLocation::without_project(Some(Path::new("relative/bkpt"))).is_err());
            if tools != application.parent().unwrap() {
                let old = application.with_file_name(format!("bkpt{}", std::env::consts::EXE_SUFFIX));
                std::fs::write(old, b"older adjacent Toolkit").unwrap();
                assert_eq!(bundled_toolkit(&application).unwrap(), Some(toolkit.canonicalize().unwrap()));
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
