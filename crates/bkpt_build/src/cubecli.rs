// SPDX-License-Identifier: GPL-3.0-or-later

//! Optional tool resolution, independent of the build recipe provider. Resolution
//! never installs bundles, accepts licenses, regenerates projects or runs hardware.
use crate::{
    Provider, cmake_driver,
    execution::{self, CommandSpec, OutputBuffer, RunControl, Stream},
};
use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

const RESPONSE_LIMIT: usize = 1024 * 1024;
const METADATA_FILES: [&str; 2] = ["bundles.store.json", "bundles-lock.store.json"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub context_root: String,
    pub commands: BTreeMap<String, Command>,
    /// Compiler basenames selected only from Cube's exported tool directories.
    #[serde(default)]
    pub compilers: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Command {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

impl Settings {
    pub fn from_provider(provider: &Provider) -> Result<Self> {
        ensure!(
            provider.id == "stm32cube" && provider.schema_version == 1,
            "Unsupported tool source {} version {}",
            provider.id,
            provider.schema_version
        );
        let settings: Self = serde_json::from_value(Value::Object(provider.settings.clone()))?;
        crate::portable_path(&settings.context_root)?;
        ensure!(
            settings.commands.contains_key("cmake") && settings.commands.len() <= 2,
            "Cube tools require CMake and optionally Ninja"
        );
        for (role, command) in &settings.commands {
            ensure!(
                matches!(role.as_str(), "cmake" | "ninja"),
                "Unsupported Cube command role {role}"
            );
            // Other runtimes need their own qualified adapter, not guessed argv.
            ensure!(
                command.name == *role,
                "Choose the {role} command for this role"
            );
            if let Some(version) = &command.version {
                ensure!(
                    !version.is_empty()
                        && version.len() <= 128
                        && version.starts_with(|c: char| c.is_ascii_digit())
                        && version
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b".+-_".contains(&c)),
                    "Choose an exact Cube bundle version, or leave it blank to use the project lock"
                );
            }
        }
        ensure!(settings.compilers.len() <= 3, "Too many compiler roles");
        for (role, name) in &settings.compilers {
            ensure!(
                matches!(role.as_str(), "C" | "CXX" | "ASM"),
                "Unknown compiler language {role}"
            );
            ensure!(
                !name.is_empty()
                    && name.len() <= 128
                    && !name.starts_with('.')
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c)),
                "Compiler must be a portable executable basename"
            );
        }
        Ok(settings)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bundle {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Resolution {
    pub command: Vec<String>,
    pub bundle: Bundle,
    pub exported: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
struct FileStamp {
    size: u64,
    modified: SystemTime,
}

#[derive(Clone, Debug)]
pub struct Resolved {
    pub wrapper: PathBuf,
    pub wrapper_version: String,
    version_details: String,
    pub context: PathBuf,
    pub commands: BTreeMap<String, Resolution>,
    pub compilers: BTreeMap<String, PathBuf>,
    pub environment: BTreeMap<String, String>,
    settings: Settings,
    metadata: BTreeMap<PathBuf, Option<String>>,
    binaries: BTreeMap<PathBuf, FileStamp>,
    base_environment: BTreeMap<String, String>,
    project_bundles: Value,
}

impl Resolved {
    pub fn verify(&self) -> Result<()> {
        ensure!(
            metadata(&self.context)? == self.metadata,
            "Cube project requirements or lock changed; inspect tools and build again"
        );
        for (path, expected) in &self.binaries {
            ensure!(
                stamp(path)? == *expected,
                "Cube tool changed: {}; inspect tools and use a fresh build folder",
                path.display()
            );
        }
        Ok(())
    }

    pub fn identity(&self) -> Value {
        serde_json::json!({"wrapper":self.wrapper,"version":self.wrapper_version,"versionDetails":self.version_details,"context":self.context,
            "settings":self.settings,"commands":self.commands,"compilers":self.compilers,
            "metadata":self.metadata,"projectBundles":self.project_bundles})
    }

    pub async fn verify_resolution(&self, operation: &cmake_driver::Operation) -> Result<()> {
        self.verify()?;
        let current = resolve(&self.wrapper, &self.context, &self.settings, operation).await?;
        ensure!(
            current.identity() == self.identity()
                && current.binaries == self.binaries
                && current.environment == self.environment,
            "Cube tool resolution changed during the operation; inspect tools and build again"
        );
        Ok(())
    }

    pub fn executable(&self, role: &str) -> Result<PathBuf> {
        self.commands
            .get(role)
            .map(|resolved| PathBuf::from(&resolved.command[0]))
            .with_context(|| format!("Choose Cube's {role} command in the build unit tool source"))
    }

    pub fn cmake_arguments(&self, arguments: Vec<String>) -> Vec<String> {
        self.commands["cmake"]
            .command
            .iter()
            .skip(1)
            .cloned()
            .chain(arguments)
            .collect()
    }

    pub fn inspection_command(&self, role: &str) -> Result<Vec<String>> {
        let command = self
            .settings
            .commands
            .get(role)
            .context("Unknown Cube tool role")?;
        Ok(std::iter::once(cmake_driver::display_path(&self.wrapper))
            .chain(context_arguments(&self.context, resolve_arguments(command)))
            .collect())
    }

    /// Validate actual CMake toolchains, including toolchain-file overrides.
    pub(crate) fn verify_compilers(&self, toolchains: &Value) -> Result<()> {
        let directories =
            exported_directories(&self.commands["cmake"].exported, &self.base_environment)?;
        for toolchain in toolchains
            .as_array()
            .context("Missing compiler provenance")?
        {
            let path = toolchain
                .pointer("/compiler/path")
                .and_then(Value::as_str)
                .context("CMake did not identify a compiler path for Cube provenance")?;
            let actual = Path::new(path)
                .canonicalize()
                .context("Configured compiler is unavailable")?;
            let language = toolchain["language"].as_str().unwrap_or("");
            if let Some(expected) = self.compilers.get(language) {
                ensure!(
                    actual == *expected,
                    "Configured {language} compiler differs from the selected Cube compiler"
                );
            } else {
                ensure!(
                    directories
                        .iter()
                        .any(|directory| actual.parent() == Some(directory.as_path())),
                    "Configured {language} compiler is outside Cube's resolved tool directories; select its tool source explicitly"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn verify_build_program(&self, cache: &Value, generator: &Value) -> Result<()> {
        let value = cache["entries"]
            .as_array()
            .context("Missing CMake cache")?
            .iter()
            .find(|entry| entry["name"] == "CMAKE_MAKE_PROGRAM")
            .and_then(|entry| entry["value"].as_str())
            .context("CMake did not identify a build executable for Cube provenance")?;
        let actual = Path::new(value)
            .canonicalize()
            .context("Configured build executable is unavailable")?;
        if generator["name"]
            .as_str()
            .is_some_and(|name| name.starts_with("Ninja"))
        {
            ensure!(
                actual == self.executable("ninja")?,
                "Configured Ninja differs from the selected Cube tool"
            );
        } else {
            let directories =
                exported_directories(&self.commands["cmake"].exported, &self.base_environment)?;
            ensure!(
                directories
                    .iter()
                    .any(|directory| actual.parent() == Some(directory.as_path())),
                "Configured build executable is outside Cube's resolved tool directories"
            );
        }
        Ok(())
    }
}

/// The project watcher passes paths relative to the project root.
pub fn is_dependency_file(path: &Path, provider: &Provider) -> bool {
    if provider.id != "stm32cube" || !path.file_name().is_some_and(|name| METADATA_FILES.iter().any(|file| name == *file)) {
        return false;
    }
    let Some(context) = provider.settings.get("contextRoot").and_then(Value::as_str) else { return false; };
    let context = Path::new(context);
    let context = context.strip_prefix(".").unwrap_or(context);
    path.parent().is_some_and(|folder| folder == context.join(".settings"))
}

/// Check the same local prerequisites as resolution without running a vendor executable.
pub fn check_context(root: &Path, provider: &Provider) -> Result<()> {
    let settings = Settings::from_provider(provider)?;
    let context = project_context(root, &settings)?;
    verified_metadata(&context, &settings)?;
    Ok(())
}

fn project_context(root: &Path, settings: &Settings) -> Result<PathBuf> {
    let root = root.canonicalize()?;
    let context = root
        .join(&settings.context_root)
        .canonicalize()
        .context("Cube project context folder is unavailable")?;
    ensure!(
        context.starts_with(&root),
        "Cube context must be inside this project"
    );
    Ok(context)
}

fn verified_metadata(
    context: &Path,
    settings: &Settings,
) -> Result<(BTreeMap<PathBuf, Option<String>>, bool)> {
    let before = metadata(context)?;
    let manifest = before[&context.join(".settings").join(METADATA_FILES[0])].is_some();
    let lock = before[&context.join(".settings").join(METADATA_FILES[1])].is_some();
    ensure!(
        manifest == lock,
        "Cube project needs both requirements and a compatible platform lock. Run explicit Cube project setup before building"
    );
    if !manifest {
        ensure!(
            settings.compilers.is_empty(),
            "Cube compiler selections require project requirements and a platform lock"
        );
        ensure!(
            settings
                .commands
                .values()
                .all(|command| command.version.is_some()),
            "In Tools > Vendor CLIs, enter exact Cube bundle versions, select a project with requirements and a platform lock, or switch to local executables."
        );
        check_ancestors(context)?;
    }
    Ok((before, manifest))
}

pub(crate) fn check_ancestors(context: &Path) -> Result<()> {
    for parent in context.ancestors().skip(1) {
        for name in METADATA_FILES {
            ensure!(
                !parent.join(".settings").join(name).try_exists()?,
                "An ancestor contains Cube project settings; choose that project context explicitly"
            );
        }
    }
    Ok(())
}

pub async fn inspect(
    root: &Path,
    wrapper: &Path,
    settings: &Settings,
    operation: &cmake_driver::Operation,
) -> Result<Resolved> {
    let context = project_context(root, settings)?;
    resolve(wrapper, &context, settings, operation).await
}

async fn resolve(
    wrapper: &Path,
    context: &Path,
    settings: &Settings,
    operation: &cmake_driver::Operation,
) -> Result<Resolved> {
    ensure!(
        wrapper.is_absolute(),
        "Choose an absolute STM32CubeCLI executable on this machine"
    );
    let wrapper = wrapper
        .canonicalize()
        .context("Choose an installed STM32CubeCLI executable in Setup > Tools > Vendor CLIs")?;
    let (before, manifest) = verified_metadata(context, settings)?;
    let environment = system_environment()?;
    let mut binaries = BTreeMap::from([(wrapper.clone(), stamp(&wrapper)?)]);
    let version = probe(
        &wrapper,
        context,
        vec!["--version".into()],
        &environment,
        operation,
    )
    .await?;
    let version = String::from_utf8(version).context("Cube version is not UTF-8")?;
    let wrapper_version = version
        .lines()
        .find_map(|line| line.strip_prefix("cube wrapper version: "))
        .unwrap_or("")
        .trim()
        .to_owned();
    ensure!(
        wrapper_version == "0.10.4",
        "STM32CubeCLI version is not qualified: {wrapper_version}. This adapter currently supports 0.10.4"
    );
    let project_bundles = if manifest {
        let bytes = probe(
            &wrapper,
            context,
            vec![
                "--json".into(),
                "bundle".into(),
                "show".into(),
                "--project".into(),
            ],
            &environment,
            operation,
        )
        .await?;
        let value: Value = serde_json::from_slice(&bytes)
            .context("Cube project inspection did not return JSON")?;
        validate_project_bundles(&value, context)?;
        value
    } else {
        Value::Null
    };
    let mut commands = BTreeMap::new();
    for (role, command) in &settings.commands {
        if let Some(version) = &command.version {
            if manifest {
                ensure!(
                    project_bundles["resolved_bundles"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|bundle| applicable_platform(&bundle["platform"])
                            && bundle["name"] == command.name
                            && bundle["version"] == *version
                            && bundle["is_installed"] == true),
                    "Requested {}@{version} is not installed in this project's platform lock",
                    command.name
                );
            } else {
                let bytes = probe(
                    &wrapper,
                    context,
                    vec![
                        "--json".into(),
                        "bundle".into(),
                        "show".into(),
                        format!("{}@{version}", command.name),
                    ],
                    &environment,
                    operation,
                )
                .await?;
                let installed: Value = serde_json::from_slice(&bytes)
                    .context("Cube installed-bundle inspection did not return JSON")?;
                ensure!(
                    installed.as_array().is_some_and(|bundles| bundles
                        .iter()
                        .any(|bundle| bundle["name"] == command.name
                            && bundle["version"] == *version)),
                    "Cube bundle {}@{version} is not installed; install that exact version explicitly",
                    command.name
                );
            }
        }
        let arguments = resolve_arguments(command);
        let bytes = probe(&wrapper, context, arguments, &environment, operation).await?;
        let mut resolution: Resolution = serde_json::from_slice(&bytes)
            .context("Cube resolution did not return complete JSON")?;
        validate_resolution(&mut resolution, role, command, &wrapper, &environment)?;
        if manifest {
            ensure!(
                project_bundles["resolved_bundles"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|bundle| applicable_platform(&bundle["platform"])
                        && bundle["name"] == resolution.bundle.name
                        && bundle["version"] == resolution.bundle.version),
                "Resolved {role} does not match the project's locked bundles"
            );
        }
        binaries.insert(
            PathBuf::from(&resolution.command[0]),
            stamp(Path::new(&resolution.command[0]))?,
        );
        commands.insert(role.clone(), resolution);
    }
    if !manifest {
        let parents = commands
            .values()
            .map(|resolution| {
                PathBuf::from(&resolution.command[0])
                    .parent()
                    .unwrap()
                    .to_owned()
            })
            .collect::<BTreeSet<_>>();
        for resolution in commands.values() {
            ensure!(
                exported_directories(&resolution.exported, &environment)?
                    .iter()
                    .all(|directory| parents.contains(directory)),
                "Cube exported additional unpinned tools; use project requirements and a platform lock"
            );
        }
    }
    let mut combined = environment.clone();
    // CMake's exported PATH is authoritative: it includes the project's compiler
    // bundles in Cube order. Do not replace that order with a merged role list.
    for (key, value) in &commands["cmake"].exported {
        combined.insert(key.clone(), value.clone());
    }
    for (role, resolution) in &commands {
        for (key, value) in &resolution.exported {
            if key == "PATH" {
                continue;
            }
            ensure!(
                combined.get(key).is_none_or(|current| current == value),
                "Conflicting Cube environment variable {key} for {role}"
            );
            combined.insert(key.clone(), value.clone());
        }
    }
    let mut directories = exported_directories(&commands["cmake"].exported, &environment)?;
    for resolution in commands.values() {
        let parent = Path::new(&resolution.command[0])
            .parent()
            .context("Resolved executable has no directory")?
            .to_owned();
        if !directories.contains(&parent) {
            directories.push(parent);
        }
    }
    let system_path = std::env::split_paths(&environment["PATH"]).collect::<Vec<_>>();
    combined.insert(
        "PATH".into(),
        std::env::join_paths(directories.iter().chain(system_path.iter()))?
            .to_string_lossy()
            .into_owned(),
    );
    let mut compilers = BTreeMap::new();
    for (role, name) in &settings.compilers {
        let name = if cfg!(windows) && !name.to_ascii_lowercase().ends_with(".exe") {
            format!("{name}.exe")
        } else {
            name.clone()
        };
        let mut matches = BTreeSet::new();
        for directory in &directories {
            let candidate = directory.join(&name);
            if candidate.is_file() {
                matches.insert(candidate.canonicalize()?);
            }
        }
        ensure!(
            matches.len() == 1,
            "Cube compiler {name} is missing or ambiguous in its exported tool directories"
        );
        let path = matches.into_iter().next().unwrap();
        binaries.insert(path.clone(), stamp(&path)?);
        compilers.insert(role.clone(), path);
    }
    ensure!(
        metadata(context)? == before,
        "Cube inspection changed project requirements or lock files; review the dependency changes before building"
    );
    let result = Resolved {
        wrapper,
        wrapper_version,
        version_details: version.trim().to_owned(),
        context: context.to_owned(),
        commands,
        compilers,
        environment: combined,
        settings: settings.clone(),
        metadata: before,
        binaries,
        base_environment: environment,
        project_bundles,
    };
    result.verify()?;
    Ok(result)
}

fn resolve_arguments(command: &Command) -> Vec<String> {
    let mut arguments = vec!["--json".into()];
    if let Some(version) = &command.version {
        arguments.extend(["--with".into(), version.clone()]);
    }
    arguments.extend(["--resolve".into(), command.name.clone(), "--version".into()]);
    arguments
}

fn context_arguments(context: &Path, arguments: Vec<String>) -> Vec<String> {
    vec!["--cwd".into(), cmake_driver::display_path(context)]
        .into_iter()
        .chain(arguments)
        .collect()
}

fn applicable_platform(platform: &Value) -> bool {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    platform.as_str().is_some_and(|platform| {
        platform == "all"
            || platform == os
            || platform == format!("{}-{os}", std::env::consts::ARCH)
    })
}

fn validate_project_bundles(value: &Value, context: &Path) -> Result<()> {
    let manifest: Value = serde_json::from_slice(&cmake_driver::read_bounded(
        &context.join(".settings/bundles.store.json"),
        RESPONSE_LIMIT,
    )?)?;
    ensure!(
        value["user_bundles"] == manifest["bundles"],
        "Cube project inspection differs from its requirements file"
    );
    let required = value["user_bundles"]
        .as_array()
        .context("Cube project requirements are invalid")?;
    let resolved = value["resolved_bundles"]
        .as_array()
        .context("Cube platform lock is invalid")?;
    ensure!(
        !required.is_empty()
            && !resolved.is_empty()
            && required.len() <= 256
            && resolved.len() <= 1024,
        "Cube project has no compatible platform lock or too many bundle records"
    );
    let lock: Value = serde_json::from_slice(&cmake_driver::read_bounded(
        &context.join(".settings/bundles-lock.store.json"),
        RESPONSE_LIMIT,
    )?)?;
    let locked = lock["resolved"]
        .as_array()
        .context("Cube lock has no resolved bundle records")?;
    ensure!(locked.len() <= 4096, "Too many Cube lock records");
    let mut names = BTreeSet::new();
    for entry in locked
        .iter()
        .filter(|entry| applicable_platform(&entry["platform"]))
    {
        ensure!(
            names.insert(
                entry["name"]
                    .as_str()
                    .context("Cube lock entry has no name")?
            ),
            "Cube lock has ambiguous raw entries for this host"
        );
    }
    names.clear();
    for bundle in resolved {
        ensure!(
            locked.iter().any(|entry| entry["name"] == bundle["name"]
                && entry["version"] == bundle["version"]
                && entry["platform"] == bundle["platform"]),
            "Cube project inspection differs from its lock file"
        );
        if !applicable_platform(&bundle["platform"]) {
            continue;
        }
        ensure!(
            names.insert(bundle["name"].as_str().context("Cube bundle has no name")?),
            "Cube lock has ambiguous entries for this host"
        );
        ensure!(
            bundle["is_installed"] == true,
            "Cube bundle {} {} is not installed for this host; install project requirements explicitly",
            bundle["name"],
            bundle["version"]
        );
    }
    for bundle in required {
        ensure!(
            resolved
                .iter()
                .any(|entry| applicable_platform(&entry["platform"])
                    && entry["name"] == bundle["name"]),
            "Cube lock does not cover requirement {}; resolve project dependencies explicitly",
            bundle["name"]
        );
        ensure!(
            locked
                .iter()
                .any(|entry| applicable_platform(&entry["platform"])
                    && entry["name"] == bundle["name"]
                    && entry["selected_by"]
                        .as_array()
                        .is_some_and(|selectors| selectors
                            .iter()
                            .any(|selector| selector["name"] == bundle["name"]
                                && selector["version"] == bundle["version"]))),
            "Cube lock was resolved for different requirements; resolve project dependencies explicitly"
        );
    }
    Ok(())
}

fn validate_resolution(
    resolution: &mut Resolution,
    role: &str,
    command: &Command,
    wrapper: &Path,
    base: &BTreeMap<String, String>,
) -> Result<()> {
    ensure!(
        resolution.command.len() == 2 && resolution.command[1] == "--version",
        "Cube {role} uses wrapper/runtime indirection; this command needs a qualified adapter"
    );
    let path = PathBuf::from(&resolution.command[0]);
    ensure!(
        path.is_absolute() && path.is_file(),
        "Cube {role} did not resolve an absolute executable"
    );
    let path = path.canonicalize()?;
    ensure!(
        path != wrapper
            && path
                .file_stem()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(&command.name)),
        "Cube {role} uses an unsupported wrapper/runtime executable"
    );
    ensure!(
        resolution.bundle.name == command.name && !resolution.bundle.version.is_empty(),
        "Cube {role} bundle identity is missing or unexpected"
    );
    if let Some(version) = &command.version {
        ensure!(
            resolution.bundle.version == *version,
            "Cube {role} selected {}, but the requested exact version is {version}; include the complete bundle version such as its +st suffix",
            resolution.bundle.version
        );
    }
    ensure!(
        resolution.exported.len() <= 128,
        "Cube exported too many environment variables"
    );
    let mut normalized = BTreeMap::new();
    for (key, value) in &resolution.exported {
        ensure!(
            !key.is_empty()
                && !key.contains(['=', '\0'])
                && !value.contains('\0')
                && value.len() <= 32768,
            "Invalid Cube environment variable"
        );
        let key = if cfg!(windows) || key.eq_ignore_ascii_case("PATH") {
            key.to_ascii_uppercase()
        } else {
            key.clone()
        };
        ensure!(
            !normalized.contains_key(&key),
            "Cube exported duplicate environment variable {key}"
        );
        ensure!(
            key == "PATH"
                || (!base.keys().any(|base| base.eq_ignore_ascii_case(&key))
                    // These execution settings stay reserved even on a host
                    // where the variable happens to be unset.
                    && !["COMSPEC", "PATHEXT", "SYSTEMROOT"]
                        .iter()
                        .any(|reserved| key.eq_ignore_ascii_case(reserved))),
            "Cube cannot override host environment variable {key}"
        );
        normalized.insert(key, value.clone());
    }
    exported_directories(&normalized, base)?;
    resolution.exported = normalized;
    resolution.command = vec![path.to_string_lossy().into_owned()];
    Ok(())
}

fn exported_directories(
    exported: &BTreeMap<String, String>,
    base: &BTreeMap<String, String>,
) -> Result<Vec<PathBuf>> {
    let path = exported
        .get("PATH")
        .context("Cube did not export its tool PATH")?;
    let mut entries = std::env::split_paths(path).collect::<Vec<_>>();
    let inherited = std::env::split_paths(&base["PATH"]).collect::<Vec<_>>();
    ensure!(
        entries.ends_with(&inherited),
        "Cube PATH does not retain the controlled host environment"
    );
    entries.truncate(entries.len() - inherited.len());
    ensure!(
        !entries.is_empty() && entries.len() <= 256,
        "Cube tool PATH is empty or too large"
    );
    let mut result = Vec::new();
    for entry in entries {
        ensure!(
            entry.is_absolute() && entry.is_dir(),
            "Cube exported an unavailable or relative tool directory"
        );
        let entry = entry.canonicalize()?;
        if !result.contains(&entry) {
            result.push(entry);
        }
    }
    Ok(result)
}

fn stamp(path: &Path) -> Result<FileStamp> {
    let metadata =
        fs::metadata(path).with_context(|| format!("Tool is unavailable: {}", path.display()))?;
    ensure!(
        metadata.is_file() && metadata.len() > 0,
        "Tool is not a regular nonempty executable"
    );
    Ok(FileStamp {
        size: metadata.len(),
        modified: metadata.modified()?,
    })
}

fn metadata(context: &Path) -> Result<BTreeMap<PathBuf, Option<String>>> {
    let mut result = BTreeMap::new();
    for file in METADATA_FILES {
        let path = context.join(".settings").join(file);
        cmake_driver::regular_or_absent(&path)?;
        let hash = if path.exists() {
            let bytes = cmake_driver::read_bounded(&path, RESPONSE_LIMIT)?;
            let value: Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("Cube dependency file is invalid: {file}"))?;
            ensure!(
                value.is_object(),
                "Cube dependency file must contain an object"
            );
            use sha2::{Digest as _, Sha256};
            Some(format!("{:x}", Sha256::digest(&bytes)))
        } else {
            None
        };
        result.insert(path, hash);
    }
    Ok(result)
}

pub fn system_environment() -> Result<BTreeMap<String, String>> {
    let mut environment = execution::base_environment();
    #[cfg(windows)]
    let directories = vec![
        PathBuf::from(std::env::var_os("SystemRoot").context("SystemRoot is unavailable")?)
            .join("System32"),
    ];
    #[cfg(unix)]
    let directories = vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")];
    environment.insert(
        "PATH".into(),
        std::env::join_paths(directories)?
            .to_string_lossy()
            .into_owned(),
    );
    Ok(environment)
}

async fn probe(
    wrapper: &Path,
    context: &Path,
    arguments: Vec<String>,
    environment: &BTreeMap<String, String>,
    operation: &cmake_driver::Operation,
) -> Result<Vec<u8>> {
    let output = Arc::new(Mutex::new(OutputBuffer::new(RESPONSE_LIMIT)?));
    let result = execution::run(
        &operation.worker,
        CommandSpec {
            executable: wrapper.to_owned(),
            arguments: context_arguments(context, arguments),
            directory: context.to_owned(),
            environment: environment.clone(),
        },
        RunControl {
            cancelled: operation.cancelled.clone(),
            output: output.clone(),
            timeout: operation.timeout.min(Duration::from_secs(30)),
        },
    )
    .await?;
    let output = output
        .lock()
        .map_err(|_| anyhow::anyhow!("Cube output is unavailable"))?;
    if !result.succeeded() {
        let diagnostic: Vec<_> = output
            .chunks()
            .iter()
            .flat_map(|chunk| chunk.bytes.iter().copied())
            .take(4096)
            .collect();
        bail!(
            "Cube inspection failed ({:?}, cancelled={}, timed out={}): {}",
            result.status,
            result.cancelled,
            result.timed_out,
            String::from_utf8_lossy(&diagnostic)
        );
    }
    ensure!(
        output.dropped_bytes == 0,
        "Cube inspection output exceeds 1 MiB"
    );
    Ok(output
        .chunks()
        .iter()
        .filter(|chunk| chunk.stream == Stream::Stdout)
        .flat_map(|chunk| chunk.bytes.iter().copied())
        .collect())
}
