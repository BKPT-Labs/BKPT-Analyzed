// SPDX-License-Identifier: GPL-3.0-or-later

//! Locates the separately installed firmware tools and their knowledge packs.

pub(crate) use bkpt_firmware_client::bundle::catalog::CatalogInfo;
use bkpt_firmware_client::{
    bundle::{self, AgentModel, Bundle, Readiness, Runtime, Toolchain, catalog},
    command::{Effect, FirmwareTool, version_line},
};
use bkpt_build::{service, storage::WorkspaceSettings};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    io::Read as _,
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;

/// The user's firmware-tool choices for this computer. Stored beside the
/// debugger preferences, never in a project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FirmwareSettings {
    /// A producer-built bundle directory. Takes precedence over everything else.
    pub bundle: Option<PathBuf>,
    /// A developer's own `bkpt-fw` and route configuration, used unverified.
    pub firmware_tool: Option<PathBuf>,
    pub firmware_config: Option<PathBuf>,
    pub agent_tool: Option<PathBuf>,
    pub agent_config: Option<PathBuf>,
    pub plugin_directory: Option<PathBuf>,
    /// Overrides for the build tools. Normally absent: the tools chosen for
    /// the project in Setup are used.
    pub cmake: Option<PathBuf>,
    pub compiler_bin: Option<PathBuf>,
    pub ninja_bin: Option<PathBuf>,
    pub provider: String,
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A bundle whose file inventory matched.
    Bundle { id: String, root: PathBuf },
    /// Data-only packs checked by the firmware tool shipped with Toolkit.
    Catalogs,
    /// Tools and configuration named directly. Nothing was verified.
    Development,
}

#[derive(Clone, Debug)]
pub struct Firmware {
    pub source: Source,
    // A catalog query can run several separate processes against these routes.
    _catalog_reader: Option<std::sync::Arc<std::fs::File>>,
    pub runtime: Runtime,
    pub tool: FirmwareTool,
    pub readiness: Readiness,
    pub qualification: Vec<String>,
    /// The build tools in effect, for hosts that start their own processes.
    pub build_tools: BuildTools,
}

/// CMake and the folders a firmware build needs on its search path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildTools {
    pub toolchain: Toolchain,
    pub search_directories: Vec<PathBuf>,
    /// What `toolchain.cmake` printed for `--version`. Known only when the
    /// tools were resolved for a command that runs CMake.
    pub cmake_version: Option<String>,
    /// Tools chosen explicitly that no longer exist. They are reported, never
    /// replaced by another installation.
    pub missing: Vec<String>,
    /// Whether discovered installations were ranked by version. Without it the
    /// first one is taken, which must not replace a ranked choice.
    pub ranked: bool,
}

pub fn settings_path() -> PathBuf {
    crate::preferences::path().with_file_name("bkpt-firmware.json")
}

pub fn load_settings(path: &Path) -> Result<FirmwareSettings, String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FirmwareSettings::default());
        }
        Err(error) => return Err(format!("Cannot read {}: {error}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
    if bytes.len() as u64 > MAX_SETTINGS_BYTES {
        return Err(format!("{} exceeds 1 MiB", path.display()));
    }
    serde_json_lenient::from_slice(&bytes)
        .map_err(|error| format!("Cannot read {}: {error}", path.display()))
}

pub fn save_settings(path: &Path, settings: &FirmwareSettings) -> Result<(), String> {
    let text = serde_json::to_string_pretty(settings).map_err(|error| error.to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Cannot create {}: {error}", parent.display()))?;
    }
    let staging = path.with_extension("json.tmp");
    std::fs::write(&staging, format!("{text}\n"))
        .and_then(|()| std::fs::rename(&staging, path))
        .map_err(|error| format!("Cannot save {}: {error}", path.display()))
}

fn environment_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn bundled_directory() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let directory = executable.parent()?;
    [
        directory.join("resources/firmware"),
        directory.join("../Resources/firmware"),
    ]
    .into_iter()
    .find(|candidate| candidate.join("bundle.json").is_file())
}

/// Resolve the same project and IDE choices as Setup without creating bindings.
fn setup_tools(project_root: &Path) -> BTreeMap<String, String> {
    let defaults = bkpt_debug_runtime::app_settings::AppSettings::load(&crate::preferences::path())
        .map(|settings| settings.build_tools).unwrap_or_default();
    if let Ok(loaded) = WorkspaceSettings::load(project_root)
        && let Ok(resolved) = loaded.resolved
        && let Some(mut local) = resolved.local.valid().cloned()
    {
        if let Some(project) = resolved.project {
            crate::build_view::tools::apply_defaults(&project, &mut local, &defaults);
        } else {
            for (key, value) in defaults {
                local.tools.entry(key).or_insert(value);
            }
        }
        return local.tools;
    }
    defaults
}

/// Every choice made for a tool: the project-wide one first, then those made
/// for a single build unit or architecture. Which of them a given firmware
/// project needs is not known here, so none is dropped, including one that no
/// longer exists.
fn chosen(tools: &BTreeMap<String, String>, id: &str) -> Vec<PathBuf> {
    tools
        .get(id)
        .into_iter()
        .chain(
            tools
                .iter()
                .filter(|(key, _)| key.as_str() != id && key.rsplit('/').next() == Some(id))
                .map(|(_, path)| path),
        )
        .map(PathBuf::from)
        .collect()
}

/// The explicit choices that exist, recording the others in `missing` under `label`.
fn existing(choices: Vec<PathBuf>, label: &str, exists: fn(&Path) -> bool, missing: &mut Vec<String>) -> Vec<PathBuf> {
    choices
        .into_iter()
        .filter(|path| {
            let found = exists(path);
            if !found {
                missing.push(format!("{label} {}", path.display()));
            }
            found
        })
        .collect()
}

fn folder(path: PathBuf) -> Option<PathBuf> {
    path.parent().map(Path::to_path_buf)
}

const VERSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A failed or timed-out `--version` is tried again this many times before
/// the tool counts as not reporting one, until the executable changes.
const VERSION_ATTEMPTS: u32 = 3;

#[derive(Clone)]
struct Reported {
    stamp: Option<std::time::SystemTime>,
    version: Option<String>,
    failures: u32,
}

/// `--version` answers by executable and modification time. Discovery runs
/// again for every firmware command; starting every candidate each time would
/// not be cheap.
static REPORTED_VERSIONS: LazyLock<Mutex<HashMap<PathBuf, Reported>>> =
    LazyLock::new(Mutex::default);

#[cfg(test)]
thread_local! {
    // Per thread, so tests running alongside cannot change another test's count.
    static VERSION_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether a command needs its build tools' versions: only commands that can
/// configure or build start them, so a catalog read starts no build tool.
pub fn probes_build_tools(effect: Effect) -> bool {
    matches!(effect, Effect::WritesProject | Effect::RunsBuild)
}

/// The first line `executable --version` prints, such as `cmake version 3.28.1`,
/// or `None` when it does not answer. Starts the tool the first time, so call
/// this off the UI thread.
fn reported_version(executable: &Path, cancelled: &AtomicBool) -> Option<String> {
    remembered_version(
        executable,
        &|| {
            #[cfg(test)]
            VERSION_PROBES.with(|probes| probes.set(probes.get() + 1));
            version_line(executable, VERSION_TIMEOUT, cancelled).map_err(|error| format!("{error:#}"))
        },
        cancelled,
    )
}

fn stamp(executable: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(executable)
        .and_then(|metadata| metadata.modified())
        .ok()
}

/// The remembered answer for the unchanged executable, `None` when it was
/// never asked or its last failure may be retried. Starts nothing.
fn cached_version(executable: &Path) -> Option<Option<String>> {
    let stamp = stamp(executable);
    REPORTED_VERSIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(executable)
        .filter(|reported| reported.stamp == stamp && (reported.version.is_some() || reported.failures >= VERSION_ATTEMPTS))
        .map(|reported| reported.version.clone())
}

fn remembered_version(
    executable: &Path,
    probe: &dyn Fn() -> Result<String, String>,
    cancelled: &AtomicBool,
) -> Option<String> {
    if let Some(version) = cached_version(executable) {
        return version;
    }
    let stamp = stamp(executable);
    let (version, failed) = match probe() {
        Ok(line) => (Some(line), false),
        // A cancelled check says nothing about the tool, so it is not remembered.
        Err(_) if cancelled.load(Ordering::Relaxed) => return None,
        Err(error) => {
            log::info!("{} gave no version: {error}", executable.display());
            (None, true)
        }
    };
    let mut versions = REPORTED_VERSIONS.lock().unwrap_or_else(PoisonError::into_inner);
    let failures = versions
        .get(executable)
        .filter(|reported| reported.stamp == stamp)
        .map_or(0, |reported| reported.failures);
    versions.insert(
        executable.to_path_buf(),
        Reported { stamp, version: version.clone(), failures: if failed { failures + 1 } else { 0 } },
    );
    version
}

/// The dotted number in a `--version` line: `cmake version 4.0.1-rc1` gives
/// `[4, 0, 1]`.
fn version_numbers(line: &str) -> Option<Vec<u64>> {
    let word = line
        .split_whitespace()
        .find(|word| word.starts_with(|character: char| character.is_ascii_digit()))?;
    let mut numbers = Vec::new();
    for part in word.split('.') {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        let Ok(number) = digits.parse() else { break };
        numbers.push(number);
        if digits.len() != part.len() {
            break;
        }
    }
    (!numbers.is_empty()).then_some(numbers)
}

/// Whether a version line names a final release. `4.0.1-rc1` is a
/// prerelease of `4.0.1`; build metadata such as `4.0.1+st.3` is not, so a
/// vendor's rebuild ties with the release and discovery order decides.
fn final_release(line: &str) -> bool {
    let Some(word) = line
        .split_whitespace()
        .find(|word| word.starts_with(|character: char| character.is_ascii_digit()))
    else {
        return false;
    };
    let suffix = word.trim_start_matches(|character: char| character.is_ascii_digit() || character == '.');
    suffix.is_empty() || suffix.starts_with('+')
}

/// What ranks one installation above another: its version, then a final
/// release above its own prerelease. `None` (no readable version) ranks lowest.
fn version_rank(line: &str) -> Option<(Vec<u64>, bool)> {
    version_numbers(line).map(|numbers| (numbers, final_release(line)))
}

/// The installations, newest first. Equal versions keep discovery order, and
/// ones that report nothing readable come last.
fn ranked(candidates: Vec<PathBuf>, version: &dyn Fn(&Path) -> Option<String>) -> Vec<PathBuf> {
    let mut ranked: Vec<(Option<(Vec<u64>, bool)>, PathBuf)> = candidates
        .into_iter()
        .map(|path| (version(&path).as_deref().and_then(version_rank), path))
        .collect();
    ranked.sort_by(|left, right| right.0.cmp(&left.0));
    ranked.into_iter().map(|(_, path)| path).collect()
}

/// The discovered installation that reports the newest version.
fn newest(candidates: Vec<PathBuf>, version: &dyn Fn(&Path) -> Option<String>) -> Option<PathBuf> {
    ranked(candidates, version).into_iter().next()
}

/// This machine's installations of a build tool, newest first: the order every
/// entry point shares, Setup's proposal included. Starts each tool once for its
/// version, so call this off the UI thread.
pub fn ranked_candidates(id: &str, cancelled: &AtomicBool) -> Vec<PathBuf> {
    ranked(service::tool_candidates(id), &|executable| reported_version(executable, cancelled))
}

/// Discovery for a caller that must not start tools: the shared ranking when
/// every installation's version is already known, otherwise discovery order,
/// reported as not ranked.
fn ranked_from_cache(candidates: Vec<PathBuf>) -> (Option<PathBuf>, bool) {
    let versions: Option<Vec<Option<String>>> = candidates.iter().map(|path| cached_version(path)).collect();
    match versions {
        Some(_) => (newest(candidates, &|path| cached_version(path).flatten()), true),
        None => (candidates.into_iter().next(), false),
    }
}

/// Which CMake Studio gave `bkpt-fw` for a configure or build that failed after
/// it started, so the engineer can replace an outdated one instead of the
/// project being changed to suit it.
pub fn cmake_note(build_tools: &BuildTools) -> String {
    let used = match (&build_tools.toolchain.cmake, &build_tools.cmake_version) {
        (Some(path), Some(version)) => format!(
            "Studio gave bkpt-fw the CMake at {} ({version}).",
            path.display()
        ),
        (Some(path), None) => format!(
            "Studio gave bkpt-fw the CMake at {}, which did not report its version.",
            path.display()
        ),
        (None, _) => {
            "Studio found no CMake to choose, so bkpt-fw looked for one on the search path."
                .to_owned()
        }
    };
    format!(
        "{used} If the project needs a newer CMake, choose one under Setup > Tools; do not edit generated, vendor or SDK build files to get around a tool version."
    )
}

/// Build tools in order of authority: an override in the firmware settings,
/// the project's choice in Setup, then what Setup itself would propose from
/// the installations on this machine. With `version`, the proposal that
/// reports the newest version is taken; without it nothing is started, and
/// `cached` ranks the proposals by versions already known. A new project has
/// no choices yet, so every proposed compiler folder is searched and the
/// project's own toolchain file names the compiler it wants. An explicit
/// choice that no longer exists is reported in `missing` and never replaced.
fn build_tools(
    settings: &FirmwareSettings,
    setup: &BTreeMap<String, String>,
    propose: &dyn Fn(&str) -> Vec<PathBuf>,
    version: Option<&dyn Fn(&Path) -> Option<String>>,
    cached: &dyn Fn(Vec<PathBuf>) -> (Option<PathBuf>, bool),
) -> BuildTools {
    let mut missing = Vec::new();
    let mut ranked = true;
    let mut discovered = |id: &str| match version {
        Some(version) => newest(propose(id), version),
        None => {
            let (choice, known) = cached(propose(id));
            ranked &= known;
            choice
        }
    };
    let is_file: fn(&Path) -> bool = Path::is_file;
    let is_dir: fn(&Path) -> bool = Path::is_dir;
    let cmake_choice: Vec<PathBuf> = match settings.cmake.clone().or_else(|| environment_path("BKPT_FW_CMAKE")) {
        Some(path) => vec![path],
        None => chosen(setup, "cmake"),
    };
    let cmake = if cmake_choice.is_empty() {
        discovered("cmake")
    } else {
        existing(cmake_choice, "CMake", is_file, &mut missing).into_iter().next()
    };
    let ninja_choice: Vec<PathBuf> = match &settings.ninja_bin {
        Some(directory) => existing(vec![directory.clone()], "Ninja folder", is_dir, &mut missing),
        None => {
            let choices = chosen(setup, "ninja");
            if choices.is_empty() {
                Vec::new()
            } else {
                existing(choices, "Ninja", is_file, &mut missing).into_iter().filter_map(folder).collect()
            }
        }
    };
    let ninja_chosen = settings.ninja_bin.is_some() || !chosen(setup, "ninja").is_empty();
    let ninja_bin = if ninja_chosen {
        ninja_choice.into_iter().next()
    } else {
        discovered("ninja").and_then(folder)
    };
    let cmake_version = version.and_then(|version| cmake.as_deref().and_then(version));
    // A project can choose one compiler per architecture. All of them stay on
    // the search path; the firmware project's toolchain file names its own.
    let selected: Vec<PathBuf> = existing(chosen(setup, "compiler_c"), "C compiler", is_file, &mut missing)
        .into_iter()
        .filter_map(folder)
        .collect();
    let compiler_chosen = !chosen(setup, "compiler_c").is_empty();
    let compilers: Vec<PathBuf> = match &settings.compiler_bin {
        Some(directory) => existing(vec![directory.clone()], "Compiler folder", is_dir, &mut missing),
        None if compiler_chosen => selected,
        None => propose("compiler_c").into_iter().filter_map(folder).collect(),
    };
    // A chosen Ninja leads, so an older one beside a compiler cannot shadow it.
    let leading_ninja = ninja_bin.clone().filter(|_| ninja_chosen);
    let mut search_directories: Vec<PathBuf> = Vec::new();
    for directory in leading_ninja
        .into_iter()
        .chain(compilers.iter().cloned())
        .chain(ninja_bin.clone())
        .chain(cmake.clone().and_then(folder))
    {
        if !search_directories.contains(&directory) {
            search_directories.push(directory);
        }
    }
    BuildTools {
        toolchain: Toolchain {
            cmake,
            compiler_bin: compilers.into_iter().next(),
            ninja_bin,
        },
        search_directories,
        cmake_version,
        missing,
        ranked,
    }
}

fn tool(runtime: &Runtime, build_tools: &BuildTools) -> FirmwareTool {
    FirmwareTool {
        executable: runtime.firmware_tool.clone(),
        config: runtime.firmware_config.clone(),
        cmake: build_tools.toolchain.cmake.clone(),
        path_prefix: build_tools.search_directories.clone(),
    }
}

fn from_bundle(
    root: &Path,
    settings: &FirmwareSettings,
    build_tools: BuildTools,
    data_directory: &Path,
    cancelled: &AtomicBool,
) -> Result<Firmware, String> {
    let describe = |error: anyhow::Error| format!("{}: {error:#}", root.display());
    let bundle = Bundle::open(root).map_err(describe)?;
    let directory = bundle::runtime_directory(data_directory, &bundle);
    let fingerprint = bundle.stat_fingerprint().map_err(describe)?;
    if !bundle::verified_before(&directory, &fingerprint) {
        bundle.verify(cancelled).map_err(describe)?;
        bundle::record_verified(&directory, &fingerprint).map_err(describe)?;
    }
    let model = AgentModel {
        provider: settings.provider.clone(),
        model: settings.model.clone(),
    };
    let runtime = bundle
        .write_runtime(data_directory, &build_tools.toolchain, &model, !build_tools.ranked)
        .map_err(describe)?;
    Ok(Firmware {
        _catalog_reader: None,
        source: Source::Bundle {
            id: bundle.id().to_owned(),
            root: root.to_path_buf(),
        },
        tool: tool(&runtime, &build_tools),
        readiness: bundle.readiness(&build_tools.toolchain, &model),
        qualification: bundle.qualification().to_vec(),
        runtime,
        build_tools,
    })
}

fn catalog_engine() -> Result<PathBuf, String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    bkpt_debug_runtime::config::bundled_toolkit(&executable)?
        .map(|toolkit| toolkit.with_file_name(format!("bkpt-fw{}", std::env::consts::EXE_SUFFIX)))
        .filter(|path| path.is_file())
        .ok_or_else(|| "Enable BKPT Toolkit with its bundled bkpt-fw to use firmware catalogs.".to_owned())
}

fn pack_installer() -> Result<PathBuf, String> {
    let settings = load_settings(&settings_path())?;
    if settings.bundle.is_some()
        || environment_path("BKPT_FIRMWARE_BUNDLE").is_some()
        || bundled_directory().is_some()
        || settings.firmware_tool.is_some()
        || settings.firmware_config.is_some()
        || environment_path("BKPT_FW").is_some()
        || environment_path("BKPT_FW_CONFIG").is_some()
    {
        return Err("Studio is using a firmware bundle or custom configuration. Clear that selection before installing individual catalogs.".into());
    }
    catalog_engine()
}

pub(crate) fn installed_catalogs() -> Result<Vec<CatalogInfo>, String> {
    catalog::installed(&data_directory()).map_err(|error| format!("{error:#}"))
}

pub(crate) fn inspect_catalog(path: &Path) -> Result<CatalogInfo, String> {
    pack_installer()?;
    catalog::inspect(path).map_err(|error| format!("{error:#}"))
}

pub(crate) fn install_catalog(
    path: &Path,
    expected: &CatalogInfo,
    previous: Option<&CatalogInfo>,
) -> Result<(), String> {
    catalog::install(&data_directory(), &pack_installer()?, path, expected, previous)
        .map_err(|error| format!("{error:#}"))
}

pub(crate) fn remove_catalog(expected: &CatalogInfo) -> Result<(), String> {
    catalog::remove(&data_directory(), expected).map_err(|error| format!("{error:#}"))
}

/// Resolves the firmware tools in the documented order: the chosen bundle, the
/// `BKPT_FIRMWARE_BUNDLE` variable, a bundle installed with the application,
/// then a developer's explicit tool and route configuration. With no override,
/// installed packs use the engine inside the active Toolkit distribution.
///
/// `project_root` supplies the build tools chosen for that project in Setup;
/// pass `None` when only reading catalogs.
///
/// Hashes a bundle the first time it is seen and may look for installed
/// tools, so call this off the UI thread. Starts no build tool; use
/// `resolve_for_build` for a command that configures or builds.
pub fn resolve(
    settings: &FirmwareSettings,
    project_root: Option<&Path>,
    data_directory: &Path,
    cancelled: &AtomicBool,
) -> Result<Firmware, String> {
    resolve_with(settings, project_root, data_directory, cancelled, None)
}

/// `resolve` for a command about to configure or build: among discovered
/// installations it takes the one reporting the newest version, and records
/// the chosen CMake's version. Each tool's `--version` runs once per process
/// and is reused while the executable is unchanged.
pub fn resolve_for_build(
    settings: &FirmwareSettings,
    project_root: Option<&Path>,
    data_directory: &Path,
    cancelled: &AtomicBool,
) -> Result<Firmware, String> {
    let version = |executable: &Path| reported_version(executable, cancelled);
    resolve_with(settings, project_root, data_directory, cancelled, Some(&version))
}

fn resolve_with(
    settings: &FirmwareSettings,
    project_root: Option<&Path>,
    data_directory: &Path,
    cancelled: &AtomicBool,
    version: Option<&dyn Fn(&Path) -> Option<String>>,
) -> Result<Firmware, String> {
    let setup = project_root.map(setup_tools).unwrap_or_default();
    let build_tools = build_tools(
        settings,
        &setup,
        &|id| service::tool_candidates(id),
        version,
        &ranked_from_cache,
    );
    // A command that runs the build tools must not run substitutes for chosen ones.
    if version.is_some() && !build_tools.missing.is_empty() {
        return Err(format!(
            "These chosen build tools no longer exist: {}. Choose installed ones under Setup > Tools, or correct bkpt-firmware.json",
            build_tools.missing.join(", ")
        ));
    }
    if let Some(root) = settings
        .bundle
        .clone()
        .or_else(|| environment_path("BKPT_FIRMWARE_BUNDLE"))
        .or_else(bundled_directory)
    {
        return from_bundle(&root, settings, build_tools, data_directory, cancelled);
    }
    let firmware_tool = settings
        .firmware_tool
        .clone()
        .or_else(|| environment_path("BKPT_FW"));
    let firmware_config = settings
        .firmware_config
        .clone()
        .or_else(|| environment_path("BKPT_FW_CONFIG"));
    if firmware_tool.is_none() && firmware_config.is_none() {
        let (runtime, problems, reader) = catalog_engine()
            .and_then(|engine| catalog::runtime(data_directory, &engine).map_err(|error| format!("{error:#}")))
            .map_err(|error| format!("{error} For project generation or the native agent, choose a complete firmware bundle."))?;
        let mut readiness = Readiness { discovery: problems, ..Readiness::default() };
        readiness.assembly.push("Project generation requires a firmware foundation and SDK assets.".into());
        readiness.native_agent.push("The native agent requires a complete firmware bundle.".into());
        return Ok(Firmware {
            source: Source::Catalogs,
            _catalog_reader: Some(std::sync::Arc::new(reader)),
            tool: tool(&runtime, &build_tools),
            readiness,
            qualification: vec!["Installed capability catalogs support discovery and resource allocation.".into()],
            runtime,
            build_tools,
        });
    }
    let (Some(firmware_tool), Some(firmware_config)) = (firmware_tool, firmware_config) else {
        return Err("Select both a firmware tool and a route configuration, or clear both to use installed catalogs.".into());
    };
    let runtime = bundle::explicit_runtime(
        &firmware_tool,
        &firmware_config,
        settings
            .agent_tool
            .clone()
            .or_else(|| environment_path("BKPT_AI"))
            .as_deref(),
        settings
            .agent_config
            .clone()
            .or_else(|| environment_path("BKPT_AI_CONFIG"))
            .as_deref(),
        settings.plugin_directory.as_deref(),
    )
    .map_err(|error| format!("{error:#}"))?;
    let mut readiness = Readiness::default();
    if runtime.agent_tool.is_none() || runtime.agent_config.is_none() {
        readiness
            .native_agent
            .push("Select the native agent executable and its configuration".into());
    }
    Ok(Firmware {
        source: Source::Development,
        _catalog_reader: None,
        tool: tool(&runtime, &build_tools),
        readiness,
        qualification: vec![
            "Development setup: tools and catalogs are used as configured and were not verified."
                .into(),
        ],
        runtime,
        build_tools,
    })
}

impl BuildTools {
    /// A search path with the build tool folders ahead of the current one,
    /// for an agent process Studio does not start itself. It is a snapshot:
    /// the agent must be enabled again after tools change in Setup.
    pub fn search_path(&self) -> Option<String> {
        if self.search_directories.is_empty() {
            return None;
        }
        let current = std::env::var_os("PATH").unwrap_or_default();
        let directories = self
            .search_directories
            .iter()
            .cloned()
            .chain(std::env::split_paths(&current).filter(|directory| {
                !self.search_directories.contains(directory)
            }));
        std::env::join_paths(directories)
            .ok()
            .map(|path| path.to_string_lossy().into_owned())
    }
}

/// What a resolved firmware tool came from, cheap enough to check before
/// each request: the settings, the variables `resolve` reads, and when the
/// chosen bundle's manifest or the named tool and configuration changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    settings: FirmwareSettings,
    environment: Vec<Option<std::ffi::OsString>>,
    stamps: Vec<Option<std::time::SystemTime>>,
}

pub fn identity(settings: &FirmwareSettings) -> Identity {
    let environment = ["BKPT_FIRMWARE_BUNDLE", "BKPT_FW", "BKPT_FW_CONFIG"]
        .iter()
        .map(std::env::var_os)
        .collect();
    let bundle = settings
        .bundle
        .clone()
        .or_else(|| environment_path("BKPT_FIRMWARE_BUNDLE"))
        .or_else(bundled_directory);
    let files: Vec<PathBuf> = match bundle {
        Some(root) => vec![root.join("bundle.json")],
        None => [
            Some(catalog::index_path(&data_directory())),
            catalog_engine().ok(),
            settings
                .firmware_tool
                .clone()
                .or_else(|| environment_path("BKPT_FW")),
            settings
                .firmware_config
                .clone()
                .or_else(|| environment_path("BKPT_FW_CONFIG")),
        ]
        .into_iter()
        .flatten()
        .collect(),
    };
    Identity {
        settings: settings.clone(),
        environment,
        stamps: files
            .iter()
            .map(|file| std::fs::metadata(file).and_then(|meta| meta.modified()).ok())
            .collect(),
    }
}

pub fn data_directory() -> PathBuf {
    paths::data_dir().join("bkpt-firmware")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unranked(candidates: Vec<PathBuf>) -> (Option<PathBuf>, bool) {
        (candidates.into_iter().next(), false)
    }

    #[test]
    fn settings_round_trip_and_missing_file_is_default() {
        let directory = tempfile::tempdir().expect("settings directory");
        let path = directory.path().join("bkpt-firmware.json");
        assert_eq!(load_settings(&path), Ok(FirmwareSettings::default()));
        let settings = FirmwareSettings {
            bundle: Some(directory.path().join("bundle")),
            provider: "anthropic".into(),
            model: "model".into(),
            ..FirmwareSettings::default()
        };
        save_settings(&path, &settings).expect("save");
        assert_eq!(load_settings(&path), Ok(settings));
    }

    #[test]
    fn nothing_configured_explains_what_to_install() {
        let directory = tempfile::tempdir().expect("data directory");
        // A missing chosen bundle is reported against that folder, not silently skipped.
        let settings = FirmwareSettings {
            bundle: Some(directory.path().join("absent")),
            ..FirmwareSettings::default()
        };
        let error = resolve(&settings, None, directory.path(), &AtomicBool::new(false))
            .expect_err("missing bundle");
        assert!(error.contains("absent"));
    }

    #[test]
    fn build_tools_prefer_an_override_then_setup_then_what_is_installed() {
        let directory = tempfile::tempdir().expect("tools");
        let file = |name: &str| {
            let path = directory.path().join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
            std::fs::write(&path, b"").expect("tool");
            path
        };
        let (setup_cmake, setup_compiler) = (file("setup/cmake"), file("setup-gcc/compiler"));
        let (found_ninja, found_a, found_b) =
            (file("found/ninja"), file("arch-a/compiler"), file("arch-b/compiler"));
        let propose = |id: &str| match id {
            "cmake" => vec![file("found/cmake")],
            "ninja" => vec![found_ninja.clone()],
            "compiler_c" => vec![found_a.clone(), found_b.clone()],
            _ => Vec::new(),
        };
        // A choice made for one build unit counts when there is no project-wide one.
        let setup = BTreeMap::from([
            ("cmake".to_owned(), setup_cmake.to_string_lossy().into_owned()),
            ("debug/main/compiler_c".to_owned(), setup_compiler.to_string_lossy().into_owned()),
            ("ninja".to_owned(), directory.path().join("gone/ninja").to_string_lossy().into_owned()),
        ]);
        let from_setup = build_tools(&FirmwareSettings::default(), &setup, &propose, None, &unranked);
        assert_eq!(from_setup.toolchain.cmake, Some(setup_cmake));
        assert_eq!(from_setup.toolchain.compiler_bin, Some(directory.path().join("setup-gcc")));
        // The chosen Ninja no longer exists: it is reported, not replaced by the installed one.
        assert_eq!(from_setup.toolchain.ninja_bin, None);
        assert_eq!(from_setup.missing, [format!("Ninja {}", directory.path().join("gone/ninja").display())]);
        assert!(!from_setup.search_directories.contains(&directory.path().join("found")));
        assert_eq!(from_setup.search_directories.len(), 2);

        // Two architectures, two compilers: both reach the search path.
        let second = file("setup-other/compiler");
        let mut both = setup.clone();
        both.insert("shared/other/compiler_c".to_owned(), second.to_string_lossy().into_owned());
        let two = build_tools(&FirmwareSettings::default(), &both, &propose, None, &unranked);
        assert!(two.search_directories.contains(&directory.path().join("setup-gcc")));
        assert!(two.search_directories.contains(&directory.path().join("setup-other")));

        // Nothing chosen yet: every installed compiler is on the search path.
        let unconfigured =
            build_tools(&FirmwareSettings::default(), &BTreeMap::new(), &propose, None, &unranked);
        assert!(unconfigured.search_directories.contains(&directory.path().join("arch-a")));
        assert!(unconfigured.search_directories.contains(&directory.path().join("arch-b")));

        std::fs::create_dir_all(directory.path().join("mine")).expect("compiler folder");
        let overridden = build_tools(
            &FirmwareSettings {
                compiler_bin: Some(directory.path().join("mine")),
                ..FirmwareSettings::default()
            },
            &setup,
            &propose,
            None,
            &unranked,
        );
        assert_eq!(overridden.toolchain.compiler_bin, Some(directory.path().join("mine")));
    }

    #[test]
    fn version_numbers_read_the_dotted_number_of_a_version_line() {
        assert_eq!(version_numbers("cmake version 3.28.1"), Some(vec![3, 28, 1]));
        assert_eq!(version_numbers("cmake version 4.0.1-rc2"), Some(vec![4, 0, 1]));
        assert_eq!(version_numbers("1.12.1"), Some(vec![1, 12, 1]));
        assert_eq!(version_numbers("cmake version unknown"), None);
        assert_eq!(version_numbers(""), None);
    }

    #[test]
    fn discovered_tools_prefer_the_newest_version_and_a_choice_beats_them_all() {
        let directory = tempfile::tempdir().expect("tools");
        let file = |name: &str| {
            let path = directory.path().join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
            std::fs::write(&path, b"").expect("tool");
            path
        };
        // Discovery order puts the oldest first, as a sorted path list did.
        let (old, silent, garbled, newest_cmake, middle) = (
            file("a-old/cmake"),
            file("b-silent/cmake"),
            file("c-garbled/cmake"),
            file("d-new/cmake"),
            file("e-middle/cmake"),
        );
        let (old_ninja, new_ninja) = (file("a-ninja/ninja"), file("b-ninja/ninja"));
        let propose = |id: &str| match id {
            "cmake" => vec![
                old.clone(),
                silent.clone(),
                garbled.clone(),
                newest_cmake.clone(),
                middle.clone(),
            ],
            "ninja" => vec![old_ninja.clone(), new_ninja.clone()],
            _ => Vec::new(),
        };
        let versions = BTreeMap::from([
            (old.clone(), "cmake version 3.28.1"),
            (garbled.clone(), "cmake version unreleased"),
            (newest_cmake.clone(), "cmake version 4.0.2"),
            (middle.clone(), "cmake version 3.30.1"),
            (old_ninja.clone(), "1.11.0"),
            (new_ninja.clone(), "1.12.1"),
        ]);
        let version = |path: &Path| versions.get(path).map(|line| (*line).to_owned());

        let discovered =
            build_tools(&FirmwareSettings::default(), &BTreeMap::new(), &propose, Some(&version), &unranked);
        assert_eq!(discovered.toolchain.cmake, Some(newest_cmake.clone()));
        assert_eq!(discovered.cmake_version.as_deref(), Some("cmake version 4.0.2"));
        assert_eq!(discovered.toolchain.ninja_bin, Some(directory.path().join("b-ninja")));

        // Nothing reports a readable version: discovery order decides, as before.
        let unreadable = |_: &Path| Some("no version here".to_owned());
        let fallback =
            build_tools(&FirmwareSettings::default(), &BTreeMap::new(), &propose, Some(&unreadable), &unranked);
        assert_eq!(fallback.toolchain.cmake, Some(old.clone()));

        // An unreadable version never outranks a readable one, however old.
        assert_eq!(newest(vec![garbled.clone(), silent.clone(), old.clone()], &version), Some(old.clone()));

        // The engineer's choice in Setup wins over a newer installation.
        let setup = BTreeMap::from([(
            "cmake".to_owned(),
            old.to_string_lossy().into_owned(),
        )]);
        let chosen = build_tools(&FirmwareSettings::default(), &setup, &propose, Some(&version), &unranked);
        assert_eq!(chosen.toolchain.cmake, Some(old.clone()));
        assert_eq!(chosen.cmake_version.as_deref(), Some("cmake version 3.28.1"));

        // So does an override in the firmware settings.
        let overridden = build_tools(
            &FirmwareSettings {
                cmake: Some(middle.clone()),
                ..FirmwareSettings::default()
            },
            &setup,
            &propose,
            Some(&version),
            &unranked,
        );
        assert_eq!(overridden.toolchain.cmake, Some(middle));
    }

    #[test]
    fn a_missing_chosen_tool_is_reported_and_a_chosen_ninja_leads_the_search_path() {
        let directory = tempfile::tempdir().expect("tools");
        let file = |name: &str| {
            let path = directory.path().join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
            std::fs::write(&path, b"").expect("tool");
            path
        };
        // The compiler's folder ships an older Ninja of its own.
        let (compiler, _bundled_ninja, chosen_ninja) =
            (file("gcc/bin/compiler"), file("gcc/bin/ninja"), file("ninja-new/ninja"));
        let propose = |id: &str| match id {
            "cmake" => vec![file("found/cmake")],
            "ninja" => vec![file("found-ninja/ninja")],
            _ => Vec::new(),
        };
        let setup = BTreeMap::from([
            ("compiler_c".to_owned(), compiler.to_string_lossy().into_owned()),
            ("ninja".to_owned(), chosen_ninja.to_string_lossy().into_owned()),
        ]);
        let tools = build_tools(&FirmwareSettings::default(), &setup, &propose, None, &unranked);
        assert_eq!(tools.search_directories.first(), Some(&directory.path().join("ninja-new")));
        assert!(tools.missing.is_empty());

        let gone = directory.path().join("gone/cmake");
        let overridden = FirmwareSettings { cmake: Some(gone.clone()), ..FirmwareSettings::default() };
        let tools = build_tools(&overridden, &setup, &propose, None, &unranked);
        assert_eq!(tools.toolchain.cmake, None, "the discovered CMake does not replace the chosen one");
        assert_eq!(tools.missing, [format!("CMake {}", gone.display())]);
    }

    #[test]
    fn a_final_release_outranks_its_prerelease_in_either_discovery_order() {
        let (release, candidate, vendor) =
            (PathBuf::from("/a/cmake"), PathBuf::from("/b/cmake"), PathBuf::from("/c/cmake"));
        let versions = BTreeMap::from([
            (release.clone(), "cmake version 4.0.1"),
            (candidate.clone(), "cmake version 4.0.1-rc1"),
            (vendor.clone(), "cmake version 4.0.1+st.3"),
        ]);
        let version = |path: &Path| versions.get(path).map(|line| (*line).to_owned());
        assert_eq!(newest(vec![candidate.clone(), release.clone()], &version), Some(release.clone()));
        assert_eq!(newest(vec![release.clone(), candidate.clone()], &version), Some(release.clone()));
        // Build metadata is not a prerelease: a vendor rebuild ties and discovery order decides.
        assert_eq!(newest(vec![vendor.clone(), release.clone()], &version), Some(vendor.clone()));
        assert_eq!(newest(vec![candidate.clone(), vendor.clone()], &version), Some(vendor));
        assert!(final_release("1.12.1") && !final_release("4.0.1-rc2") && final_release("4.0.1+st.3"));
    }

    #[test]
    fn a_failed_version_probe_is_tried_again_and_the_answer_is_kept() {
        let directory = tempfile::tempdir().expect("tools");
        let executable = directory.path().join("slow-cmake");
        std::fs::write(&executable, b"").expect("tool");
        let calls = std::cell::Cell::new(0);
        let probe = || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 { Err("timed out".to_owned()) } else { Ok("cmake version 4.0.2".to_owned()) }
        };
        let cancelled = AtomicBool::new(false);
        assert_eq!(remembered_version(&executable, &probe, &cancelled), None);
        assert_eq!(cached_version(&executable), None, "a single failure is not remembered as final");
        assert_eq!(remembered_version(&executable, &probe, &cancelled).as_deref(), Some("cmake version 4.0.2"));
        assert_eq!(remembered_version(&executable, &probe, &cancelled).as_deref(), Some("cmake version 4.0.2"));
        assert_eq!(calls.get(), 2, "a known version is not asked again");

        let silent = directory.path().join("silent-cmake");
        std::fs::write(&silent, b"").expect("tool");
        let never = || Err::<String, String>("no answer".to_owned());
        for _ in 0..VERSION_ATTEMPTS {
            assert_eq!(remembered_version(&silent, &never, &cancelled), None);
        }
        assert_eq!(cached_version(&silent), Some(None), "it stops asking after repeated failures");
    }

    #[test]
    fn a_resolve_that_cannot_start_tools_ranks_only_by_known_versions() {
        let directory = tempfile::tempdir().expect("tools");
        let (old, new) = (directory.path().join("old-cmake"), directory.path().join("new-cmake"));
        std::fs::write(&old, b"").expect("tool");
        std::fs::write(&new, b"").expect("tool");
        let cancelled = AtomicBool::new(false);
        assert_eq!(ranked_from_cache(vec![old.clone(), new.clone()]), (Some(old.clone()), false));
        remembered_version(&old, &|| Ok("cmake version 3.28.1".to_owned()), &cancelled);
        remembered_version(&new, &|| Ok("cmake version 4.0.2".to_owned()), &cancelled);
        assert_eq!(ranked_from_cache(vec![old, new.clone()]), (Some(new), true));
    }

    #[test]
    fn only_commands_that_configure_or_build_start_build_tools() {
        assert!(!probes_build_tools(Effect::Read));
        assert!(!probes_build_tools(Effect::WritesFile));
        assert!(probes_build_tools(Effect::WritesProject));
        assert!(probes_build_tools(Effect::RunsBuild));

        // A catalog read resolves with this machine's real discovery and must
        // start none of the build tools it finds.
        let directory = tempfile::tempdir().expect("data directory");
        let settings = FirmwareSettings {
            bundle: Some(directory.path().join("absent")),
            ..FirmwareSettings::default()
        };
        let before = VERSION_PROBES.with(std::cell::Cell::get);
        resolve(&settings, None, directory.path(), &AtomicBool::new(false))
            .expect_err("missing bundle");
        assert_eq!(VERSION_PROBES.with(std::cell::Cell::get), before);

        let probed = std::cell::Cell::new(0);
        let counting = |_: &Path| {
            probed.set(probed.get() + 1);
            Some("cmake version 4.0.2".to_owned())
        };
        let propose = |_: &str| vec![directory.path().join("cmake")];
        let cold = build_tools(&FirmwareSettings::default(), &BTreeMap::new(), &propose, None, &unranked);
        assert_eq!(cold.cmake_version, None);
        assert_eq!(probed.get(), 0);
        let warm =
            build_tools(&FirmwareSettings::default(), &BTreeMap::new(), &propose, Some(&counting), &unranked);
        assert_eq!(warm.cmake_version.as_deref(), Some("cmake version 4.0.2"));
        assert!(probed.get() > 0);
    }

    #[test]
    fn the_cmake_note_names_the_tool_and_version_handed_over_and_where_to_change_it() {
        let cmake = PathBuf::from("/tools/cmake-3.28/bin/cmake");
        let tools = |cmake: Option<PathBuf>, version: Option<&str>| BuildTools {
            toolchain: Toolchain {
                cmake,
                ..Toolchain::default()
            },
            cmake_version: version.map(str::to_owned),
            ..BuildTools::default()
        };
        let note = cmake_note(&tools(Some(cmake.clone()), Some("cmake version 3.28.1")));
        assert!(note.contains(&cmake.display().to_string()), "{note}");
        assert!(note.contains("cmake version 3.28.1"), "{note}");
        assert!(note.contains("Setup"), "{note}");
        assert!(note.contains("do not edit generated, vendor or SDK build files"), "{note}");

        let silent = cmake_note(&tools(Some(cmake), None));
        assert!(silent.contains("did not report its version"), "{silent}");
        assert!(silent.contains("Setup"), "{silent}");

        let none = cmake_note(&tools(None, None));
        assert!(none.contains("search path"), "{none}");
        assert!(!none.contains("gave bkpt-fw the CMake"), "{none}");
    }
}
