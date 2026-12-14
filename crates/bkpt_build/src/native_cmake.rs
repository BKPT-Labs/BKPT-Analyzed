// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{
    cmake_driver::{
        CmakeSettings, CmakeUnit, cmake_literal, display_path, no_follow, regular_or_absent,
        safe_directory, write_owned,
    },
    resources::{Membership, Resource, Sources},
};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub cmake: CmakeSettings,
    pub targets: Vec<Target>,
    #[serde(skip)]
    pub include_bindings: BTreeMap<String, PathBuf>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TargetKind {
    Executable,
    StaticLibrary,
    ObjectLibrary,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Target {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_name: Option<String>,
    pub kind: TargetKind,
    pub sources: Sources,
    #[serde(default)]
    pub include_directories: Vec<crate::includes::Directory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_group: Option<String>,
    #[serde(default)]
    pub defines: Vec<String>,
    /// Each inner vector is one option group; preserve repeated flags with operands.
    #[serde(default)]
    pub compile_options: Vec<Vec<String>>,
    #[serde(default)]
    pub link_options: Vec<Vec<String>>,
    #[serde(default)]
    pub libraries: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub linker_inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linker_script: Option<String>,
    pub artifact_suffix: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Prepared {
    pub files: BTreeMap<String, String>,
    pub resources: BTreeMap<String, BTreeMap<String, Resource>>,
    settings: Settings,
    root: PathBuf,
    build: PathBuf,
    outputs: Vec<PathBuf>,
}

pub struct Staged {
    pub source: PathBuf,
    pub prepared: Prepared,
    _slot: RecipeSlot,
}

pub(crate) fn owns_nested_recipe(unit: &CmakeUnit) -> Result<bool> {
    let build = crate::cmake_driver::canonical_future(&unit.build)?;
    let source = unit.source.canonicalize()?;
    if source != build.join("bkpt-recipe") {
        return Ok(false);
    }
    let owner = source.join(".bkpt-recipe.json");
    regular_or_absent(&owner)?;
    let identity: serde_json::Value =
        serde_json::from_slice(&crate::cmake_driver::read_bounded(&owner, 64 * 1024)?)?;
    let project = identity["project"]
        .as_str()
        .context("Native recipe project identity")?;
    let project = Path::new(project).canonicalize()?;
    ensure!(
        identity["schemaVersion"] == 1
            && identity["binding"] == unit.identity
            && identity["build"] == serde_json::to_value(&build)?
            && !project.starts_with(&build),
        "Native recipe ownership does not match this build folder"
    );
    Ok(true)
}

impl Settings {
    pub fn from_provider(provider: &crate::Provider) -> Result<Self> {
        ensure!(
            provider.id == "native-cmake" && (1..=4).contains(&provider.schema_version),
            "Unsupported native CMake provider version"
        );
        let settings: Self =
            serde_json::from_value(serde_json::Value::Object(provider.settings.clone()))?;
        ensure!(provider.schema_version >= 4 || settings.targets.iter().all(|target| target.output_name.is_none()), "Named output files require native CMake settings version 4");
        ensure!(
            provider.schema_version >= 3
                || settings
                    .targets
                    .iter()
                    .all(|target| target.include_group.is_none()
                        && target.include_directories.iter().all(|directory| matches!(
                            directory,
                            crate::includes::Directory::Relative(_)
                        ))),
            "Shared/external include directories require native CMake settings version 3"
        );
        ensure!(
            provider.schema_version >= 2
                || settings
                    .targets
                    .iter()
                    .all(|target| target.linker_script.is_none()),
            "Selecting a linker script requires native CMake settings version 2"
        );
        settings.validate()?;
        Ok(settings)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.cmake
                .timeout_seconds
                .is_none_or(|seconds| (1..=86_400).contains(&seconds)),
            "Command timeout must be between 1 and 86400 seconds"
        );
        ensure!(
            self.cmake.configure_preset.is_none() && self.cmake.build_preset.is_none(),
            "Native-owned recipes use explicit settings; import an existing CMake recipe to use its presets"
        );
        ensure!(
            !self.targets.is_empty() && self.targets.len() <= 256,
            "Choose 1..256 native targets"
        );
        let mut names = BTreeSet::new();
        for target in &self.targets {
            target_name(&target.name)?;
            if let Some(name) = &target.output_name {
                ensure!(!name.trim().is_empty() && name.len() <= 240 && !name.ends_with(['.', ' ']) && name != "." && name != ".." && !name.chars().any(|character| character.is_control() || "<>:\"/\\|?*;$".contains(character)), "Output filename must be a portable basename without a folder or extension suffix");
                let stem = name.split('.').next().unwrap_or_default().to_uppercase();
                ensure!(!["CON", "PRN", "AUX", "NUL", "CLOCK$"].contains(&stem.as_str()) && !["COM", "LPT"].iter().any(|prefix| stem.strip_prefix(prefix).is_some_and(|tail| ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"].contains(&tail))), "Output filename is reserved on Windows; choose another name");
            }
            ensure!(
                names.insert(&target.name),
                "Duplicate native target {}",
                target.name
            );
            target.sources.validate()?;
            ensure!(
                target.include_directories.len() <= 4096,
                "Too many include directories"
            );
            for directory in &target.include_directories {
                directory.validate()?;
            }
            if let Some(group) = &target.include_group {
                crate::text(group, "Shared include reference")?;
            }
            for values in [&target.linker_inputs] {
                ensure!(values.len() <= 4096, "Too many target input paths");
                for value in values {
                    crate::portable_path(value)?;
                    literal(value)?;
                }
            }
            if let Some(script) = &target.linker_script {
                crate::portable_path(script)?;
                literal(script)?;
                ensure!(
                    !target
                        .link_options
                        .iter()
                        .flatten()
                        .any(|option| option.split(',').any(|arg| (arg == "-T"
                            || arg.starts_with("-T"))
                            && !["-Ttext", "-Tdata", "-Tbss"]
                                .iter()
                                .any(|prefix| arg.starts_with(prefix))
                            || arg == "--script"
                            || arg.starts_with("--script="))),
                    "Choose the linker script in one place: clear the script field or remove -T/--script from linker flags"
                );
            }
            for values in [&target.defines, &target.libraries, &target.depends_on] {
                ensure!(values.len() <= 4096, "Too many target settings");
                for value in values {
                    literal(value)?;
                }
            }
            for groups in [&target.compile_options, &target.link_options] {
                ensure!(
                    groups.len() <= 4096,
                    "Too many compiler/linker option groups"
                );
                for group in groups {
                    ensure!(
                        !group.is_empty() && group.len() <= 256,
                        "Option groups must contain 1..256 arguments"
                    );
                    for argument in group {
                        literal(argument)?;
                    }
                }
            }
            ensure!(
                target.kind == TargetKind::Executable || target.link_options.is_empty(),
                "Link options apply to executable targets; static/object libraries do not perform this link step"
            );
            if let Some(suffix) = &target.artifact_suffix {
                literal(suffix)?;
                ensure!(
                    suffix.starts_with('.') && !suffix.contains(['/', '\\']),
                    "Artifact suffix must start with a dot and contain no path separators"
                );
            }
        }
        for target in &self.targets {
            for dependency in &target.depends_on {
                ensure!(
                    names.contains(dependency) && dependency != &target.name,
                    "Invalid target dependency {dependency}"
                );
            }
        }
        Ok(())
    }

    /// Produces explicit source lists. No CMake GLOB or source-project writes.
    pub fn prepare(&self, root: &Path, build: &Path, all_outputs: &[PathBuf]) -> Result<Prepared> {
        self.validate()?;
        let root = root.canonicalize()?;
        let build = crate::cmake_driver::canonical_future(build)?;
        let mut files = BTreeMap::new();
        let mut resources = BTreeMap::new();
        let mut languages = BTreeSet::new();
        let mut body = String::new();
        let mut source_storage = 0;
        let mut entries_left = crate::resources::Scan::default();
        let mut qualified_inputs = BTreeSet::new();
        let mut input_cost = 0;
        for target in &self.targets {
            let inventory =
                target
                    .sources
                    .expand_with_budget(&root, all_outputs, &mut entries_left)?;
            for input in inventory
                .values()
                .filter(|resource| resource.membership == Membership::Compiled)
                .map(|resource| resource.path.clone())
                .chain(
                    target
                        .linker_inputs
                        .iter()
                        .chain(target.linker_script.iter())
                        .map(|path| root.join(path)),
                )
            {
                if qualified_inputs.insert(input.clone()) {
                    input_cost += input
                        .to_string_lossy()
                        .len()
                        .saturating_mul(6)
                        .saturating_add(80);
                }
            }
            ensure!(
                input_cost <= 5 * 1024 * 1024,
                "Native compiled input inventory exceeds the qualification budget; narrow source selection or split build units"
            );
            source_storage += inventory
                .iter()
                .map(|(path, resource)| {
                    path.len()
                        + resource.path.to_string_lossy().len()
                        + resource.options.iter().map(String::len).sum::<usize>()
                        + 192
                })
                .sum::<usize>();
            ensure!(
                source_storage <= 64 * 1024 * 1024 && qualified_inputs.len() <= 32768,
                "Native target inventory exceeds its 64 MiB / 32768 compiled-input limit; split build units"
            );
            ensure!(
                inventory
                    .values()
                    .any(|resource| resource.membership == Membership::Compiled),
                "Target {} has no compiled sources; include at least one C, C++ or assembly file",
                target.name
            );
            let identity = format!("{:x}", Sha256::digest(target.name.as_bytes()));
            // Leave room for compiler object paths below a project-local build root.
            let directory = format!("targets/{}", &identity[..16]);
            ensure!(
                !files.contains_key(&format!("{directory}/CMakeLists.txt")),
                "Native target directory identity collision; rename one target"
            );
            body.push_str(&format!(
                "add_subdirectory({})\n",
                cmake_literal(&directory)
            ));
            let name = cmake_literal(&target.name);
            let mut script = "# SPDX-License-Identifier: GPL-3.0-or-later\n# Generated from BKPT project settings.\n".to_owned();
            script.push_str(&match target.kind {
                TargetKind::Executable => format!("add_executable({name}\n"),
                TargetKind::StaticLibrary => format!("add_library({name} STATIC\n"),
                TargetKind::ObjectLibrary => format!("add_library({name} OBJECT\n"),
            });
            for resource in inventory
                .values()
                .filter(|resource| resource.membership == Membership::Compiled)
            {
                script.push_str(&format!(
                    "  {}\n",
                    cmake_literal(&literal(&display_path(&resource.path))?)
                ));
            }
            script.push_str(")\n");
            if let Some(output_name) = &target.output_name {
                script.push_str(&format!("set_target_properties({name} PROPERTIES OUTPUT_NAME {})\n", cmake_literal(&literal(output_name)?)));
            }
            if target.kind == TargetKind::Executable {
                script.push_str(&format!(
                    "set_target_properties({name} PROPERTIES RUNTIME_OUTPUT_DIRECTORY {})\n",
                    cmake_literal(&literal(&display_path(&build))?)
                ));
            }
            for resource in inventory
                .values()
                .filter(|resource| resource.membership == Membership::Compiled)
            {
                let path = cmake_literal(&display_path(&resource.path));
                if let Some(language) = resource.language {
                    languages.insert(language);
                    script.push_str(&format!(
                        "set_source_files_properties({path} PROPERTIES LANGUAGE {language})\n"
                    ));
                }
                if !resource.options.is_empty() {
                    let options = resource
                        .options
                        .iter()
                        .map(|value| expand(value, &root, &build))
                        .collect::<Result<Vec<_>>>()?
                        .join(";");
                    script.push_str(&format!(
                        "set_source_files_properties({path} PROPERTIES COMPILE_OPTIONS {})\n",
                        cmake_literal(&options)
                    ));
                }
            }
            for (command, values) in [
                ("target_compile_definitions", &target.defines),
                ("target_link_libraries", &target.libraries),
            ] {
                if !values.is_empty() {
                    script.push_str(&format!("{command}({name} PRIVATE"));
                    for value in values {
                        script.push_str(&format!(
                            " {}",
                            cmake_literal(&expand(value, &root, &build)?)
                        ));
                    }
                    script.push_str(")\n");
                }
            }
            ensure!(
                target.include_group.is_none(),
                "Resolve shared include settings before preparing a build"
            );
            if !target.include_directories.is_empty() {
                for directory in &target.include_directories {
                    let path = directory.resolve(&root, &self.include_bindings)?;
                    ensure!(
                        path.is_dir(),
                        "Include directory is not a folder: {}",
                        path.display()
                    );
                    script.push_str(&format!(
                        "target_include_directories({name} {}PRIVATE {})\n",
                        if directory.system() { "SYSTEM " } else { "" },
                        cmake_literal(&literal(&display_path(&path))?)
                    ));
                }
            }
            for (command, groups) in [
                ("target_compile_options", &target.compile_options),
                ("target_link_options", &target.link_options),
            ] {
                if groups.is_empty() {
                    continue;
                }
                script.push_str(&format!("{command}({name} PRIVATE"));
                for group in groups {
                    let arguments = group
                        .iter()
                        .map(|value| Ok(shell_argument(&expand(value, &root, &build)?)))
                        .collect::<Result<Vec<_>>>()?
                        .join(" ");
                    script.push_str(&format!(
                        " {}",
                        cmake_literal(&format!("SHELL:{arguments}"))
                    ));
                }
                script.push_str(")\n");
            }
            for input in target
                .linker_inputs
                .iter()
                .chain(target.linker_script.iter())
            {
                let selected_script = target.linker_script.as_ref() == Some(input);
                let path = local_input(&root, input)?;
                ensure!(
                    path.is_file(),
                    "Linker input is not a file: {}",
                    path.display()
                );
                let input = literal(&display_path(&path))?;
                if selected_script {
                    script.push_str(&format!(
                        "target_link_options({name} PRIVATE {})\n",
                        cmake_literal(&format!("-T{input}"))
                    ));
                    let directory = literal(&display_path(
                        path.parent().context("Linker script directory")?,
                    ))?;
                    script.push_str(&format!(
                        "target_link_directories({name} PRIVATE {})\n",
                        cmake_literal(&directory)
                    ));
                }
                let copy = build
                    .join(".bkpt-native-inputs")
                    .join(format!("{:x}", Sha256::digest(input.as_bytes())));
                script.push_str(&format!("configure_file({} {} COPYONLY)\nset_property(TARGET {name} APPEND PROPERTY LINK_DEPENDS {})\n", cmake_literal(&input), cmake_literal(&literal(&display_path(&copy))?), cmake_literal(&input)));
            }
            if let Some(suffix) = &target.artifact_suffix {
                script.push_str(&format!(
                    "set_target_properties({name} PROPERTIES SUFFIX {})\n",
                    cmake_literal(suffix)
                ));
            }
            files.insert(format!("{directory}/CMakeLists.txt"), script);
            resources.insert(target.name.clone(), inventory);
        }
        for target in &self.targets {
            if !target.depends_on.is_empty() {
                body.push_str(&format!("add_dependencies({}", cmake_literal(&target.name)));
                for dependency in &target.depends_on {
                    body.push_str(&format!(" {}", cmake_literal(dependency)));
                }
                body.push_str(")\n");
            }
        }
        let languages = ["C", "CXX", "ASM"]
            .into_iter()
            .filter(|language| languages.contains(language))
            .collect::<Vec<_>>()
            .join(" ");
        files.insert("CMakeLists.txt".into(), format!("# SPDX-License-Identifier: GPL-3.0-or-later\n# Generated from BKPT project settings.\ncmake_minimum_required(VERSION 3.31)\nset(CMAKE_EXPORT_COMPILE_COMMANDS ON)\nproject(BKPTNative LANGUAGES {languages})\n{body}"));
        ensure!(
            files.values().map(String::len).sum::<usize>() <= 8 * 1024 * 1024,
            "Generated native recipe exceeds 8 MiB"
        );
        Ok(Prepared {
            files,
            resources,
            settings: self.clone(),
            root,
            build,
            outputs: all_outputs.to_vec(),
        })
    }
}

impl Prepared {
    pub(crate) fn has_external_includes(&self) -> bool {
        !self.settings.include_bindings.is_empty()
    }

    pub(crate) fn required_targets(&self, targets: &[String]) -> BTreeSet<String> {
        let mut selected: BTreeSet<_> = targets.iter().cloned().collect();
        let mut pending = targets.to_vec();
        while let Some(name) = pending.pop() {
            if let Some(target) = self
                .settings
                .targets
                .iter()
                .find(|target| target.name == name)
            {
                for dependency in target.depends_on.iter().chain(&target.libraries) {
                    if selected.insert(dependency.clone()) {
                        pending.push(dependency.clone());
                    }
                }
            }
        }
        selected
    }

    pub(crate) fn compiled_sources(&self, targets: &[String]) -> BTreeSet<PathBuf> {
        let selected = self.required_targets(targets);
        self.resources
            .iter()
            .filter(|(name, _)| selected.contains(*name))
            .flat_map(|(_, resources)| resources.values())
            .filter(|resource| {
                resource.membership == Membership::Compiled
                    && matches!(resource.language, Some("C" | "CXX"))
            })
            .map(|resource| resource.path.clone())
            .collect()
    }

    pub(crate) fn header_search_folders(&self) -> Result<BTreeSet<PathBuf>> {
        self.settings
            .targets
            .iter()
            .flat_map(|target| &target.include_directories)
            .map(|directory| directory.resolve(&self.root, &self.settings.include_bindings))
            .collect()
    }
    pub fn verify_recipe(&self, source: &Path) -> Result<()> {
        for (relative, contents) in &self.files {
            let path = source.join(relative);
            regular_or_absent(&path)?;
            ensure!(
                fs::metadata(&path)?.len() == contents.len() as u64
                    && fs::read(&path)? == contents.as_bytes(),
                "Generated recipe changed during the operation: {relative}"
            );
        }
        Ok(())
    }

    pub fn verify_inputs(&self) -> Result<()> {
        let next = self
            .settings
            .prepare(&self.root, &self.build, &self.outputs)?;
        ensure!(
            next.files == self.files,
            "Native source membership changed during the operation; configure again"
        );
        Ok(())
    }

    pub fn stage(self, cache: &Path, unit: &CmakeUnit) -> Result<Staged> {
        let slot = RecipeSlot::acquire(cache, &self.root, &self.build, unit)?;
        slot.write(&self)?;
        Ok(Staged {
            source: slot.source.clone(),
            prepared: self,
            _slot: slot,
        })
    }

    pub fn verify_snapshot(&self, snapshot: &crate::cmake::Snapshot) -> Result<()> {
        for (name, inventory) in &self.resources {
            let targets: Vec<_> = snapshot
                .targets
                .values()
                .filter(|target| &target.name == name)
                .collect();
            ensure!(
                targets.len() == 1,
                "Native target {name} is missing or ambiguous in CMake's reply"
            );
            let actual = targets[0]
                .sources
                .iter()
                .filter(|source| source.compile_group_index.is_some())
                .map(|source| {
                    Ok(Path::new(&snapshot.source_root)
                        .join(&source.path)
                        .canonicalize()?)
                })
                .collect::<Result<BTreeSet<_>>>()?;
            let expected = inventory
                .values()
                .filter(|resource| resource.membership == Membership::Compiled)
                .map(|resource| resource.path.clone())
                .collect::<BTreeSet<_>>();
            ensure!(
                actual == expected,
                "Native recipe drift for {name}: CMake's compiled sources differ from the selected resource rules"
            );
        }
        Ok(())
    }
}

fn literal(value: &str) -> Result<String> {
    crate::text(value, "Native recipe value")?;
    ensure!(
        !value.contains(';') && !value.contains("$<"),
        "Native recipe values cannot contain semicolons or CMake generator expressions"
    );
    Ok(value.into())
}

fn expand(value: &str, root: &Path, build: &Path) -> Result<String> {
    literal(
        &value
            .replace("${projectDir}", &display_path(root))
            .replace("${buildDir}", &display_path(build)),
    )
}

fn target_name(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && value.len() <= 128
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ['_', '-', '.'].contains(&c))
            && !["all", "clean", "help", "install", "test"].contains(&value),
        "Use a unique native target name with letters, numbers, underscores, hyphens or dots (not a reserved build target)"
    );
    Ok(())
}

fn local_input(root: &Path, path: &str) -> Result<PathBuf> {
    crate::portable_path(path)?;
    let path = root.join(path).canonicalize()?;
    ensure!(
        path.starts_with(root),
        "External input requires an explicit local binding: {}",
        path.display()
    );
    Ok(path)
}

fn shell_argument(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

struct RecipeSlot {
    source: PathBuf,
    _lock: File,
}
impl RecipeSlot {
    fn acquire(cache: &Path, root: &Path, build: &Path, unit: &CmakeUnit) -> Result<Self> {
        ensure!(
            cache.is_absolute(),
            "Native recipe cache must be an absolute local path"
        );
        let cache = crate::cmake_driver::canonical_future(cache)?;
        let identity = serde_json::to_vec(
            &serde_json::json!({"schemaVersion":1,"project":root,"build":build,"binding":unit.identity}),
        )?;
        let nested = cache == build;
        let source = if nested {
            build.join("bkpt-recipe")
        } else {
            cache.join(format!("{:x}", Sha256::digest(&identity)))
        };
        let canonical_source = crate::cmake_driver::canonical_future(&source)?;
        ensure!(
            nested && canonical_source == build.join("bkpt-recipe")
                || !canonical_source.starts_with(build) && !build.starts_with(&canonical_source),
            "Native recipe and build folder overlap unexpectedly"
        );
        if nested && build.exists() {
            let state = build.join(".bkpt-build.json");
            if state.exists() {
                let previous: serde_json::Value = serde_json::from_slice(
                    &crate::cmake_driver::read_bounded(&state, crate::cmake_driver::STATE_LIMIT)?,
                )?;
                ensure!(
                    previous["identity"]["source"] == serde_json::to_value(&canonical_source)?,
                    "This folder uses an older native recipe location. Choose a fresh project build folder; existing outputs are retained."
                );
            } else {
                for entry in fs::read_dir(build)? {
                    let path = entry?.path();
                    ensure!(
                        path == source || path == build.join(".bkpt-build.lock"),
                        "Choose an empty build folder; existing files will not be adopted"
                    );
                }
            }
        }
        fs::create_dir_all(&cache)?;
        safe_directory(&cache, &source)?;
        let lock_path = source.join(".bkpt-recipe.lock");
        regular_or_absent(&lock_path)?;
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        no_follow(&mut options);
        let lock = options.open(&lock_path)?;
        lock.try_lock()
            .context("This native recipe is in use by another build operation")?;
        let owner = source.join(".bkpt-recipe.json");
        regular_or_absent(&owner)?;
        if owner.exists() {
            ensure!(
                fs::metadata(&owner)?.len() <= 64 * 1024 && fs::read(&owner)? == identity,
                "Native recipe cache ownership changed; choose a fresh build folder"
            );
        } else {
            for entry in fs::read_dir(&source)? {
                ensure!(
                    entry?.path() == lock_path,
                    "Native recipe cache is not empty and has no ownership record"
                );
            }
            write_owned(&owner, &identity)?;
        }
        Ok(Self {
            source,
            _lock: lock,
        })
    }
    fn write(&self, prepared: &Prepared) -> Result<()> {
        for (relative, contents) in &prepared.files {
            let path = self.source.join(relative);
            safe_directory(&self.source, path.parent().context("Recipe directory")?)?;
            regular_or_absent(&path)?;
            if path.exists()
                && fs::metadata(&path)?.len() == contents.len() as u64
                && fs::read(&path)? == contents.as_bytes()
            {
                continue;
            }
            write_owned(&path, contents.as_bytes())?;
        }
        Ok(())
    }
}

pub(crate) struct Pending {
    settings: Settings,
    root: PathBuf,
    build: PathBuf,
    outputs: Vec<PathBuf>,
    slot: RecipeSlot,
}
impl Pending {
    pub fn new(
        settings: Settings,
        cache: &Path,
        unit: &CmakeUnit,
        outputs: &[PathBuf],
    ) -> Result<Self> {
        let root = unit.source.canonicalize()?;
        let build = crate::cmake_driver::canonical_future(&unit.build)?;
        let slot = RecipeSlot::acquire(cache, &root, &build, unit)?;
        Ok(Self {
            settings,
            root,
            build,
            outputs: outputs.to_vec(),
            slot,
        })
    }
    pub fn source(&self) -> &Path {
        &self.slot.source
    }
    pub fn prepare(&self) -> Result<Prepared> {
        let prepared = self
            .settings
            .prepare(&self.root, &self.build, &self.outputs)?;
        self.slot.write(&prepared)?;
        Ok(prepared)
    }
}
