// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{
    BuildProject, ImageKey, LocalBindings,
    cmake_driver::{BuildOutcome, CmakeSettings, CmakeUnit, Operation},
    execution,
    storage::WorkspaceSettings,
};
use anyhow::{Context as _, Result, ensure};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

#[derive(Debug)]
pub struct ProjectOutcome {
    pub configuration: String,
    pub units: BTreeMap<String, UnitOutcome>,
    pub failure: Option<String>,
}

#[derive(Debug)]
pub enum UnitReport {
    Cmake {
        snapshot: crate::cmake::Snapshot,
        compile_database: crate::compile_context::Database,
    },
    External {
        stage: Option<std::sync::Arc<crate::stage::Stage>>,
        targets: Vec<String>,
        changes: crate::stage::Changes,
    },
}

#[derive(Debug)]
pub struct UnitOutcome {
    pub report: UnitReport,
    pub artifacts: BTreeMap<String, crate::receipt::BuiltArtifact>,
    pub hook_outputs: BTreeMap<String, crate::receipt::BuiltArtifact>,
    pub warnings: Vec<String>,
}
impl UnitOutcome {
    pub fn cmake(&self) -> Option<&crate::cmake::Snapshot> {
        match &self.report {
            UnitReport::Cmake { snapshot, .. } => Some(snapshot),
            _ => None,
        }
    }
    pub fn image_targets(&self) -> Vec<&str> {
        match &self.report {
            UnitReport::Cmake { snapshot, .. } => snapshot
                .targets
                .values()
                .filter(|target| target.kind == "EXECUTABLE")
                .map(|target| target.name.as_str())
                .collect(),
            UnitReport::External { targets, .. } => targets.iter().map(String::as_str).collect(),
        }
    }
}
impl From<BuildOutcome> for UnitOutcome {
    fn from(outcome: BuildOutcome) -> Self {
        Self {
            report: UnitReport::Cmake {
                snapshot: outcome.snapshot,
                compile_database: outcome.compile_database,
            },
            artifacts: outcome.artifacts,
            hook_outputs: outcome.hook_outputs,
            warnings: outcome.warnings,
        }
    }
}
impl From<crate::external::Outcome> for UnitOutcome {
    fn from(outcome: crate::external::Outcome) -> Self {
        Self {
            report: UnitReport::External {
                stage: outcome.stage,
                targets: outcome.targets,
                changes: outcome.changes,
            },
            artifacts: outcome.artifacts,
            hook_outputs: BTreeMap::new(),
            warnings: outcome.warnings,
        }
    }
}

pub struct SavedSettings {
    pub base: WorkspaceSettings,
    pub error: Option<String>,
}

/// Carries inspected build settings, rebasing only independently saved debug
/// fields. A general reload would incorrectly approve concurrent build edits.
pub fn save_settings(
    mut base: WorkspaceSettings,
    project: &BuildProject,
    local: &LocalBindings,
    reviewed: Option<&Value>,
) -> SavedSettings {
    let result = (|| -> Result<()> {
        for directory in local
            .build_directories
            .values()
            .flat_map(|units| units.values())
        {
            crate::cmake_driver::validate_output_directory(Path::new(directory))?;
        }
        base = base.refresh_debug_changes()?;
        if !base.resolved.as_ref().is_ok_and(|current|
            current.project.as_ref() == Some(project) && current.local.valid() == Some(local))
        {
            let saved = base.save_build(project, local, reviewed)?;
            base.accept_written(saved);
        }
        Ok(())
    })();
    SavedSettings {
        base,
        error: result.err().map(|error| format!("{error:#}")),
    }
}

/// Native Windows tools run against local volumes. Check the selected path before
/// discovery and the resolved root before execution (a junction can change drives).
pub fn validate_native_build_root(root: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        if let Some(Component::Prefix(prefix)) = root.components().next() {
            match prefix.kind() {
                Prefix::UNC(server, _) | Prefix::VerbatimUNC(server, _) => {
                    let wsl = server.eq_ignore_ascii_case("wsl$") || server.eq_ignore_ascii_case("wsl.localhost");
                    anyhow::bail!(if wsl { "Native Windows builds cannot run in a WSL project. Open a project on a local Windows drive to build." }
                        else { "Native Windows builds cannot run from a network share. Open a project on a local Windows drive to build." });
                }
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    let drive = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
                    // GetDriveTypeW takes a terminated drive root. DRIVE_REMOTE is 4.
                    if unsafe { GetDriveTypeW(drive.as_ptr()) } == 4 {
                        anyhow::bail!("Native Windows builds cannot run from a mapped network drive. Open a project on a local Windows drive to build.");
                    }
                }
                _ => {}
            }
        }
    }
    #[cfg(not(windows))]
    let _ = root;
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
fn native_build_rejects_unc_roots_before_accessing_the_share() {
    for path in [r"\\wsl$\Ubuntu\firmware", r"\\?\UNC\WSL.LOCALHOST\Debian\firmware"] {
        assert!(validate_native_build_root(Path::new(path)).unwrap_err().to_string().contains("WSL project"));
    }
    for path in [r"\\server\firmware", r"\\?\UNC\server\share\project"] {
        assert!(validate_native_build_root(Path::new(path)).unwrap_err().to_string().contains("network share"));
    }
    assert!(validate_native_build_root(Path::new(r"relative\project")).is_ok());
}

/// The GUI checks workspace trust before calling this service. No project scripts
/// run during load/discovery; execution begins only from an explicit user action.
pub async fn run_project(
    root: &Path,
    configuration: &str,
    selected: &[ImageKey],
    build: bool,
    operation: &Operation,
) -> Result<ProjectOutcome> {
    validate_native_build_root(root)?;
    let loaded = WorkspaceSettings::load(root)?;
    run_saved_project(&loaded, configuration, selected, build, operation).await
}

/// Validate every configuration together, before creating recipes or running tools.
/// Canonical ancestors also catch different spellings of the same output location.
pub fn validate_output_bindings(project: &BuildProject, local: &LocalBindings) -> Result<()> {
    let mut directories = Vec::new();
    for configuration in &project.configurations {
        let Some(bindings) = local.build_directories.get(&configuration.id) else { continue; };
        for unit in &configuration.units {
            let Some(directory) = bindings.get(&unit.id) else { continue; };
            let label = format!("{} / {}", configuration.label, unit.label);
            crate::cmake_driver::validate_output_directory(Path::new(directory))
                .with_context(|| format!("Choose a valid output folder for {label}"))?;
            let path = crate::cmake_driver::canonical_future(Path::new(directory))?;
            #[cfg(windows)]
            let path = PathBuf::from(path.to_string_lossy().to_lowercase());
            directories.push((path, label));
        }
    }
    directories.sort_by(|a, b| a.0.cmp(&b.0));
    for adjacent in directories.windows(2) {
        let (first, first_label) = &adjacent[0];
        let (second, second_label) = &adjacent[1];
        ensure!(!second.starts_with(first), "Output folders for {first_label} and {second_label} overlap. Choose separate folders for each application and configuration.");
    }
    Ok(())
}

fn cmake_unit(
    root: &Path,
    project: &BuildProject,
    configuration: &str,
    local: &LocalBindings,
    unit: &crate::BuildUnit,
    mut settings: CmakeSettings,
    tool_source: Option<std::sync::Arc<crate::cubecli::Resolved>>,
) -> Result<CmakeUnit> {
    if tool_source.is_none()
        && settings
            .generator
            .as_deref()
            .is_some_and(|generator| generator.starts_with("Ninja"))
    {
        tool(local, configuration, &unit.id, "ninja").with_context(|| {
            format!("Choose Ninja for {} in Setup > Tools", unit.label)
        })?;
    }
    for (id, variable) in [
        ("ninja", "CMAKE_MAKE_PROGRAM"),
        ("compiler_c", "CMAKE_C_COMPILER"),
        ("compiler_cxx", "CMAKE_CXX_COMPILER"),
    ] {
        if tool_source.is_some() {
            continue;
        }
        if id == "ninja"
            && !settings
                .generator
                .as_deref()
                .is_some_and(|generator| generator.starts_with("Ninja"))
        {
            continue;
        }
        if local.tools.contains_key(id)
            || local
                .tools
                .contains_key(&format!("{configuration}/{}/{id}", unit.id))
        {
            let path = tool(local, configuration, &unit.id, id)?;
            let path = cmake_tool_path(&path);
            if id == "compiler_c" && unit.provider.id == "native-cmake" {
                settings.cache_variables.entry("CMAKE_ASM_COMPILER".into()).or_insert_with(|| path.clone());
            }
            for (key, value) in &settings.cache_variables {
                if key.split(':').next() == Some(variable) {
                    ensure!(cmake_tool_path(Path::new(value)) == path,
                        "{key} in CMake variables conflicts with the selection in Tools. Remove the cache entry or select the same executable.");
                }
            }
            settings.cache_variables.insert(variable.into(), path);
        }
    }
    let source = root.join(&unit.source_root).canonicalize()?;
    let directory = local
        .build_directories
        .get(configuration)
        .and_then(|units| units.get(&unit.id))
        .with_context(|| format!("Choose a build directory for {}", unit.label))?;
    let build = PathBuf::from(directory);
    let build = crate::cmake_driver::canonical_future(&build)?;
    ensure!(
        !source.starts_with(&build),
        "Build directory must not contain the source directory"
    );
    let (cmake, environment) = if let Some(tools) = &tool_source {
        if settings
            .generator
            .as_deref()
            .is_some_and(|generator| generator.starts_with("Ninja"))
        {
            let ninja = tools.executable("ninja")?;
            settings.cache_variables.insert(
                "CMAKE_MAKE_PROGRAM".into(),
                crate::cmake_driver::display_path(&ninja),
            );
        }
        for (language, path) in &tools.compilers {
            settings.cache_variables.insert(
                format!("CMAKE_{language}_COMPILER"),
                crate::cmake_driver::display_path(path),
            );
        }
        (tools.executable("cmake")?, tools.environment.clone())
    } else {
        (
            tool(local, configuration, &unit.id, "cmake")?,
            tool_environment(local, configuration, &unit.id, (unit.provider.id == "cmake").then_some(project))?,
        )
    };
    Ok(CmakeUnit {
        source,
        build,
        cmake,
        environment,
        tool_source,
        settings,
        identity: format!(
            "{}/{}/{}/{}",
            project.id, configuration, unit.id, std::env::consts::OS
        ),
    })
}

/// Reconstruct only fully qualified local CMake builds. Other providers require
/// their original live tool or staging guards, so they must prepare afresh.
pub fn reopen_saved_project(
    loaded: &WorkspaceSettings,
    configuration: &str,
    changed: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<ProjectOutcome> {
    ensure!(loaded.ready(), "Incomplete build settings");
    let current = loaded.refresh_debug_changes()?;
    let root = current.root();
    validate_native_build_root(root)?;
    let resolved = loaded.resolved.as_ref().map_err(|error| anyhow::anyhow!(error.clone()))?;
    let project = resolved.project.as_ref().context("No build project")?;
    let local = effective_tools(project, resolved.local.valid().context("Missing tool bindings")?);
    validate_output_bindings(project, &local)?;
    let plan = project.plan(configuration)?;
    ensure!(!plan.images.is_empty(), "No mapped images");
    let outputs = local.build_directories.values().flat_map(|dirs| dirs.values().map(PathBuf::from)).collect::<Vec<_>>();
    let run = crate::cmake_driver::ProjectRun::new(project, configuration, &local)?;
    let mut batch = None;
    let settings = std::sync::Arc::new(loaded.clone());
    let mut units = BTreeMap::new();
    for unit in plan.stages.iter().flatten() {
        crate::receipt::cancelled(&changed)?;
        ensure!(unit.tool_source.is_none() && unit.hooks.is_empty(), "This build requires live tool or hook validation");
        let native = if unit.provider.id == "native-cmake" {
            let mut native = crate::includes::settings(project, configuration, &unit.id)?;
            crate::includes::bind(&mut native, project, &local)?;
            Some(native)
        } else { None };
        let cmake = match &native {
            Some(native) => native.cmake.clone(),
            None => CmakeSettings::from_provider(&unit.provider)?,
        };
        let mut recipe = cmake_unit(root, project, configuration, &local, unit, cmake, None)?;
        crate::cmake_driver::validate_output_directory(&recipe.build)?;
        let prepared = if let Some(native) = native {
            let prepared = native.prepare(&recipe.source, &recipe.build, &outputs)?;
            recipe.source = recipe.build.join("bkpt-recipe");
            ensure!(crate::native_cmake::owns_nested_recipe(&recipe)?, "Missing native recipe");
            Some(prepared)
        } else { None };
        let targets = plan.images.iter().filter(|binding| binding.unit == unit.id)
            .map(|binding| binding.artifact.as_str()).collect::<Vec<_>>();
        let mut outcome = crate::cmake_driver::reopen(recipe, prepared, &targets, &run, &mut batch,
            changed.clone())?;
        for artifact in outcome.artifacts.values_mut() {
            artifact.settings = Some(settings.clone());
        }
        units.insert(unit.id.clone(), outcome.into());
    }
    Ok(ProjectOutcome { configuration: configuration.into(), units, failure: None })
}

pub async fn run_saved_project(
    loaded: &WorkspaceSettings,
    configuration: &str,
    selected: &[ImageKey],
    build: bool,
    operation: &Operation,
) -> Result<ProjectOutcome> {
    validate_native_build_root(loaded.root())?;
    let current = loaded.refresh_debug_changes()?;
    let root = current.root();
    validate_native_build_root(root)?;
    let _project_lease = crate::hooks::ProjectLease::acquire(root)?;
    ensure!(
        loaded.ready(),
        "Resolve project settings and this machine's tool bindings before building"
    );
    let resolved = loaded
        .resolved
        .as_ref()
        .map_err(|error| anyhow::anyhow!(error.clone()))?;
    let project = resolved
        .project
        .as_ref()
        .context("Save a build project first")?;
    let local = resolved
        .local
        .valid()
        .context("Bind tools on this machine first")?;
    let effective = effective_tools(project, local);
    let local = &effective;
    validate_output_bindings(project, local)?;
    for directory in local
        .build_directories
        .values()
        .flat_map(|units| units.values())
    {
        crate::cmake_driver::validate_output_directory(Path::new(directory))?;
    }
    ensure!(
        !local.tools.contains_key("compiler_c") && !local.tools.contains_key("compiler_cxx"),
        "Legacy compiler selections need an architecture. In Setup > Tools, select the matching compiler under Shared tools (or each application), then clear the visible Legacy compiler selection."
    );
    let plan = if selected.is_empty() {
        project.plan(configuration)?
    } else {
        project.plan_images(configuration, selected)?
    };
    let mut units = BTreeMap::new();
    let mut native_settings = BTreeMap::new();
    let mut external_units = BTreeMap::new();
    for unit in plan.stages.iter().flatten() {
        if unit.provider.id == "external-build" {
            external_units.insert(
                unit.id.clone(),
                crate::external::prepare(
                    root,
                    local,
                    configuration,
                    unit,
                    format!(
                        "{}/{}/{}/{}",
                        project.id, configuration, unit.id, std::env::consts::OS
                    ),
                )?,
            );
            continue;
        }
        let settings = match unit.provider.id.as_str() {
            "cmake" => CmakeSettings::from_provider(&unit.provider)?,
            "native-cmake" => {
                let mut native = crate::includes::settings(project, configuration, &unit.id)?;
                crate::includes::bind(&mut native, project, local)?;
                let cmake = native.cmake.clone();
                native_settings.insert(unit.id.clone(), native);
                cmake
            }
            _ => anyhow::bail!(
                "Build provider {} version {} is not supported for execution",
                unit.provider.id,
                unit.provider.schema_version
            ),
        };
        let tool_source = if let Some(provider) = &unit.tool_source {
            let source_settings = crate::cubecli::Settings::from_provider(provider)?;
            // Selecting a tool source makes local executable choices inactive,
            // retaining them for switching back without mixing the two sources.
            let wrapper = tool(local, configuration, &unit.id, "cube")?;
            Some(std::sync::Arc::new(
                crate::cubecli::inspect(root, &wrapper, &source_settings, operation).await?,
            ))
        } else {
            None
        };
        units.insert(unit.id.clone(), cmake_unit(root, project, configuration, local, unit, settings, tool_source)?);
    }
    let directories: Vec<_> = units
        .values()
        .map(|unit| &unit.build)
        .chain(external_units.values().map(|unit| &unit.build))
        .collect();
    for (index, directory) in directories.iter().enumerate() {
        for other in directories.iter().skip(index + 1) {
            ensure!(
                !directory.starts_with(other) && !other.starts_with(directory),
                "Build units require separate, non-overlapping directories"
            );
        }
    }
    let mut outcomes: BTreeMap<String, UnitOutcome> = BTreeMap::new();
    let receipt_settings = std::sync::Arc::new(loaded.clone());
    let project_run = crate::cmake_driver::ProjectRun::new(project, configuration, local)?;
    for unit in units.values() {
        operation.qualify(unit).await?;
    }
    let mut hook_plans = BTreeMap::new();
    let mut generated = crate::hooks::Outputs::new();
    for unit in &plan.configuration.units {
        let build = local
            .build_directories
            .get(configuration)
            .and_then(|directories| directories.get(&unit.id))
            .map(PathBuf::from);
        for (path, origin) in crate::hooks::declared_outputs(root, build.as_deref(), unit)? {
            ensure!(
                generated.insert(path.clone(), origin).is_none(),
                "Build units declare the same generated output: {path}"
            );
        }
    }
    for (id, external) in &external_units {
        let mut dependencies = std::collections::BTreeSet::new();
        let mut pending = plan
            .configuration
            .units
            .iter()
            .find(|unit| &unit.id == id)
            .context("Original build unit")?
            .depends_on
            .clone();
        while let Some(id) = pending.pop() {
            if dependencies.insert(id.clone()) {
                let unit = plan
                    .configuration
                    .units
                    .iter()
                    .find(|unit| unit.id == id)
                    .context("Build dependency")?;
                pending.extend(unit.depends_on.iter().cloned());
            }
        }
        for (other_configuration, directories) in &local.build_directories {
            for (producer, directory) in directories {
                if other_configuration == configuration && producer == id {
                    continue;
                }
                let directory = crate::cmake_driver::canonical_future(Path::new(directory))?;
                if directory.starts_with(&external.source) {
                    ensure!(
                        external.excludes(&directory),
                        "Build folder for {other_configuration}/{producer} is inside {id}'s source closure. Move it outside that closure, or list its relative folder in the original builder's generated folders; excluded outputs are not copied for consumption."
                    );
                    let planned = other_configuration == configuration
                        && (units.contains_key(producer) || external_units.contains_key(producer));
                    ensure!(
                        !planned || dependencies.contains(producer),
                        "Original builder {id} must build after planned unit {producer}, which writes inside its source closure"
                    );
                }
            }
        }
        for (producer, _, _, path) in generated.values() {
            if producer != id && path.starts_with(&external.source) {
                ensure!(
                    dependencies.contains(producer),
                    "Generated source {} belongs to {producer}; {id} must build after that unit",
                    path.display()
                );
            }
        }
    }
    let targets_for = |unit: &crate::BuildUnit| -> Vec<String> {
        if selected.is_empty() {
            return Vec::new();
        }
        let targets: Vec<_> = plan
            .images
            .iter()
            .filter(|binding| binding.unit == unit.id)
            .map(|binding| binding.artifact.clone())
            .collect();
        if targets.is_empty() && unit.hooks.iter().any(|hook| hook.image.is_some()) {
            plan.configuration
                .images
                .iter()
                .filter(|binding| binding.unit == unit.id)
                .map(|binding| binding.artifact.clone())
                .collect()
        } else {
            targets
        }
    };
    for unit in plan.stages.iter().flatten() {
        let Some(cmake) = units.get(&unit.id) else {
            continue;
        };
        let hooks = crate::hooks::Plan::new(
            root,
            &cmake.source,
            &cmake.build,
            plan.configuration,
            unit,
            local,
            &cmake.environment,
            &generated,
        )?;
        hooks.validate_selection(build, &targets_for(unit))?;
        hooks.validate_input_locations(
            &units
                .values()
                .map(|unit| unit.build.clone())
                .chain(external_units.values().map(|unit| unit.build.clone()))
                .collect::<Vec<_>>(),
        )?;
        for path in hooks.output_paths() {
            ensure!(
                !units
                    .iter()
                    .map(|(id, unit)| (id, &unit.build))
                    .chain(external_units.iter().map(|(id, unit)| (id, &unit.build)))
                    .any(|(id, directory)| id != &unit.id && path.starts_with(directory)),
                "Hook output belongs to another build unit: {}",
                path.display()
            );
        }
        hook_plans.insert(unit.id.clone(), hooks);
    }
    let mut native_recipes = BTreeMap::new();
    if !native_settings.is_empty() {
        let outputs: Vec<_> = local
            .build_directories
            .values()
            .flat_map(|units| units.values().map(PathBuf::from))
            .collect();
        for (id, settings) in native_settings {
            let unit = units.get_mut(&id).context("Native build unit")?;
            let pending = crate::native_cmake::Pending::new(settings, &unit.build, unit, &outputs)?;
            unit.source = pending.source().to_owned();
            native_recipes.insert(id, pending);
        }
    }
    for (id, unit) in &units {
        if !native_recipes.contains_key(id) {
            unit.preflight()?;
        }
    }
    let mut failure = None;
    let mut unready = std::collections::BTreeSet::new();
    for unit in plan.stages.iter().flatten() {
        if unit
            .depends_on
            .iter()
            .any(|dependency| unready.contains(dependency))
        {
            unready.insert(unit.id.clone());
            let reason = format!(
                "Skipped {} because a required build unit reported validation warnings",
                unit.label
            );
            failure = Some(
                failure
                    .map(|failure| format!("{failure}\n{reason}"))
                    .unwrap_or(reason),
            );
            continue;
        }
        if operation.cancelled.load(Ordering::Acquire) {
            failure = Some(format!(
                "Build cancelled before {}. Completed units remain listed below.",
                unit.label
            ));
            break;
        }
        if let Err(error) = loaded.refresh_debug_changes() {
            failure = Some(format!("{error:#}"));
            break;
        }
        let targets = targets_for(unit);
        let mut dependencies = std::collections::BTreeSet::new();
        let mut pending = unit.depends_on.clone();
        while let Some(id) = pending.pop() {
            if dependencies.insert(id.clone())
                && let Some(dependency) = plan.configuration.units.iter().find(|unit| unit.id == id)
            {
                pending.extend(dependency.depends_on.iter().cloned());
            }
        }
        let produced = outcomes
            .iter()
            .filter(|(id, _)| dependencies.contains(*id))
            .flat_map(|(_, outcome)| outcome.hook_outputs.values())
            .map(|artifact| (artifact.path.clone(), artifact.fingerprint.clone()))
            .collect();
        let outcome: Result<UnitOutcome> = if let Some(external) = external_units.get(&unit.id) {
            external
                .execute(operation, build.then_some(targets.as_slice()))
                .await
                .map(Into::into)
        } else {
            operation
                .execute_project(
                    &units[&unit.id],
                    build.then_some(targets.as_slice()),
                    native_recipes.get(&unit.id),
                    &hook_plans[&unit.id],
                    &produced,
                    &project_run,
                )
                .await
                .map(Into::into)
        }
        .with_context(|| format!("{}: {}", plan.configuration.label, unit.label));
        match outcome {
            Ok(mut outcome) => {
                if !outcome.warnings.is_empty() {
                    unready.insert(unit.id.clone());
                }
                for artifact in outcome
                    .artifacts
                    .values_mut()
                    .chain(outcome.hook_outputs.values_mut())
                {
                    artifact.settings = Some(receipt_settings.clone());
                }
                outcomes.insert(unit.id.clone(), outcome);
            }
            Err(error) => {
                if let Some(configured) =
                    error.downcast_ref::<crate::cmake_driver::ConfiguredFailure>()
                {
                    outcomes.insert(
                        unit.id.clone(),
                        UnitOutcome {
                            report: UnitReport::Cmake {
                                snapshot: configured.snapshot.clone(),
                                compile_database: configured.compile_database.clone(),
                            },
                            artifacts: BTreeMap::new(),
                            hook_outputs: BTreeMap::new(),
                            warnings: Vec::new(),
                        },
                    );
                }
                failure = Some(format!("{error:#}"));
                break;
            }
        }
    }
    if let Err(error) = loaded.refresh_debug_changes() {
        let changed = format!("Settings changed during the operation: {error:#}");
        failure = Some(
            failure
                .map(|failure| format!("{failure}\n{changed}"))
                .unwrap_or(changed),
        );
    }
    let warnings: Vec<_> = outcomes
        .values()
        .flat_map(|outcome| outcome.warnings.iter().cloned())
        .collect();
    if !warnings.is_empty() {
        let warning = format!(
            "Build validation reported warnings. Affected units have no images ready to use.\n{}",
            warnings.join("\n")
        );
        failure = Some(
            failure
                .map(|failure| format!("{failure}\n{warning}"))
                .unwrap_or(warning),
        );
    }
    Ok(ProjectOutcome {
        configuration: configuration.into(),
        units: outcomes,
        failure,
    })
}

pub fn effective_tools(project: &BuildProject, local: &LocalBindings) -> LocalBindings {
    let mut effective = local.clone();
    for configuration in &project.configurations {
        for unit in &configuration.units {
            if unit.provider.id != "native-cmake" { continue; }
            let Some(core) = project.processors.iter().find(|core| unit.extra.get("bkptImage").is_some_and(|image| image["coreRole"] == core.id)) else { continue; };
            for tool in ["compiler_c", "compiler_cxx"] {
                if let Some(path) = local.tools.get(&format!("shared/{}/{tool}", core.architecture)) {
                    effective.tools.entry(format!("{}/{}/{tool}", configuration.id, unit.id)).or_insert_with(|| path.clone());
                }
            }
        }
    }
    effective
}

// Windows command discovery can return GCC.EXE while CMake's toolchain
// resolves gcc.exe. A case change makes CMake discard the cross-build cache.
// Keep a selected wrapper or symlink intact when the resolved path differs.
fn cmake_tool_path(path: &Path) -> String {
    let selected = crate::cmake_driver::display_path(path);
    #[cfg(windows)]
    if let Ok(resolved) = path.canonicalize() {
        let actual = crate::cmake_driver::display_path(&resolved);
        if selected.eq_ignore_ascii_case(&actual) {
            return actual;
        }
        // A short directory name or junction can expand during resolution.
        if let (Some(name), Some(installed)) = (path.file_name(), resolved.file_name())
            && name.eq_ignore_ascii_case(installed)
        {
            return crate::cmake_driver::display_path(&path.with_file_name(installed));
        }
    }
    selected
}

#[cfg(windows)]
#[test]
fn cmake_receives_the_installed_executable_case() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let installed = folder.path().join("test-compiler.exe");
    std::fs::write(&installed, b"")?;
    let discovered = folder.path().join("test-compiler.EXE");
    assert_eq!(cmake_tool_path(&discovered), cmake_tool_path(&installed));
    assert!(cmake_tool_path(&discovered).ends_with("/test-compiler.exe"));
    Ok(())
}

pub fn tool(local: &LocalBindings, configuration: &str, unit: &str, id: &str) -> Result<PathBuf> {
    let path = local
        .tools
        .get(&format!("{configuration}/{unit}/{id}"))
        .or_else(|| local.tools.get(id))
        .with_context(|| format!("Choose the {id} executable for this machine"))?;
    let path = PathBuf::from(path);
    ensure!(
        path.is_absolute() && path.is_file(),
        "Tool {id} is unavailable: {}",
        path.display()
    );
    Ok(path)
}

pub fn environment(
    local: &LocalBindings,
    configuration: &str,
    unit: &str,
) -> Result<BTreeMap<String, String>> {
    tool_environment(local, configuration, unit, None)
}

fn tool_environment(
    local: &LocalBindings,
    configuration: &str,
    unit: &str,
    cmake_project: Option<&BuildProject>,
) -> Result<BTreeMap<String, String>> {
    let mut environment = execution::base_environment();
    let mut directories = Vec::new();
    let prefix = format!("{configuration}/{unit}/");
    let selected = local
        .tools
        .iter()
        .filter(|(id, _)| id.starts_with(&prefix))
        .chain(local.tools.iter().filter(|(id, _)| {
            !id.contains('/') && !local.tools.contains_key(&format!("{prefix}{id}"))
        }));
    for (id, path) in selected {
        if !["cmake", "ninja", "compiler_c", "compiler_cxx"]
            .contains(&id.rsplit('/').next().unwrap_or(""))
        {
            continue;
        }
        if let Some(parent) = Path::new(path).parent() {
            if !directories.contains(&parent.to_owned()) {
                directories.push(parent.to_owned());
            }
        }
    }
    // A CMake toolchain can name its own compiler. Make the configured tool folders
    // discoverable without injecting a compiler into the CMake cache.
    if let Some(project) = cmake_project {
        for core in &project.processors {
            for role in ["compiler_c", "compiler_cxx"] {
                if let Some(path) = local.tools.get(&format!("shared/{}/{role}", core.architecture))
                    && let Some(parent) = Path::new(path).parent()
                    && !directories.iter().any(|directory| directory == parent)
                {
                    directories.push(parent.to_owned());
                }
            }
        }
    }
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        directories.push(PathBuf::from(root).join("System32"));
    }
    #[cfg(unix)]
    directories.extend([PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
    environment.insert(
        "PATH".into(),
        std::env::join_paths(directories)?
            .to_string_lossy()
            .into_owned(),
    );
    Ok(environment)
}

pub fn new_cmake_project(label: &str, architecture: &str) -> Result<BuildProject> {
    let project: BuildProject = serde_json::from_value(serde_json::json!({
        "schemaVersion":1,"id":"application","label":label,
        "processors":[{"id":"cpu","label":"CPU","architecture":architecture}],
        "images":[{"key":{"coreRole":"cpu","imageId":"application"},"label":"Application"}],
        "configurations":[{"id":"default","label":"Default","units":[{"id":"main","label":"Application","sourceRoot":".","provider":{"id":"cmake","schemaVersion":1,"settings":{"generator":"Ninja"}}}],"images":[]}]
    }))?;
    project.validate()?;
    Ok(project)
}

/// Bounded passive proposals. Missing or ambiguous installations remain visible
/// editable choices; scanning never starts the discovered executables.
pub fn tool_candidates(id: &str) -> Vec<PathBuf> {
    let executables: &[&str] = match id {
        "cmake" => &["cmake"],
        "ninja" => &["ninja"],
        "cube" => &["cube"],
        "compiler_c" => &[
            "arm-none-eabi-gcc",
            "riscv-none-elf-gcc",
            "riscv64-unknown-elf-gcc",
            "riscv-none-embed-gcc",
            "gcc",
            "clang",
        ],
        "compiler_cxx" => &[
            "arm-none-eabi-g++",
            "riscv-none-elf-g++",
            "riscv64-unknown-elf-g++",
            "riscv-none-embed-g++",
            "g++",
            "clang++",
        ],
        _ => return Vec::new(),
    };
    let mut candidates: Vec<_> = executables
        .iter()
        .flat_map(|executable| candidates_for_executable(id, executable))
        .collect();
    candidates.sort();
    candidates.dedup();
    candidates
}

fn candidates_for_executable(id: &str, executable: &str) -> Vec<PathBuf> {
    let name = format!("{executable}{}", if cfg!(windows) { ".exe" } else { "" });
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os(format!("BKPT_{}", id.to_ascii_uppercase())) {
        candidates.push(PathBuf::from(path));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(
            std::env::split_paths(&path)
                .take(128)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(&name)),
        );
    }
    if let Some(root) = std::env::var_os("STM32CUBECLT_ROOT") {
        let root = PathBuf::from(root);
        candidates.push(
            root.join(match id {
                "cmake" => "CMake/bin",
                "ninja" => "Ninja/bin",
                _ => "GNU-tools-for-STM32/bin",
            })
            .join(&name),
        );
    }
    #[cfg(windows)]
    {
        if let Some(root) = std::env::var_os("ProgramFiles") {
            candidates.push(PathBuf::from(root).join("CMake/bin").join(&name));
        }
        if let Some(root) = std::env::var_os("LOCALAPPDATA") {
            let package = match id {
                "cmake" => "cmake",
                "ninja" => "ninja",
                _ => "gnu-tools-for-stm32",
            };
            if let Ok(entries) =
                std::fs::read_dir(PathBuf::from(root).join("stm32cube/bundles").join(package))
            {
                for entry in entries.take(64).flatten() {
                    candidates.push(entry.path().join("bin").join(&name));
                }
            }
        }
    }
    candidates.retain(|path| path.is_absolute() && path.is_file());
    candidates.sort();
    candidates.dedup();
    candidates
}
