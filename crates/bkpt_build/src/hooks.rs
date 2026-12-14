// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{
    BuildUnit, Configuration, ImageKey, LocalBindings,
    cmake_driver::{self, Operation},
    execution::{self, CommandSpec, RunControl, Stream, ToolStatus},
};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    BeforeConfigure,
    BeforeBuild,
    AfterBuild,
}

fn phase_order(phase: Phase) -> u8 {
    match phase {
        Phase::BeforeConfigure => 0,
        Phase::BeforeBuild => 1,
        Phase::AfterBuild => 2,
    }
}

pub(crate) fn path_key(path: &Path) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.into_owned()
    }
}

pub(crate) type Outputs = BTreeMap<String, (String, Phase, usize, PathBuf)>;

pub(crate) fn declared_outputs(
    root: &Path,
    build: Option<&Path>,
    unit: &BuildUnit,
) -> Result<Outputs> {
    let mut outputs = Outputs::new();
    for (index, hook) in unit.hooks.iter().enumerate() {
        for output in &hook.outputs {
            let path = if let Some(relative) = output.strip_prefix("${buildDir}/") {
                let Some(build) = build else {
                    continue;
                };
                build.join(relative)
            } else {
                root.join(output)
            };
            let path = cmake_driver::canonical_future(&path)?;
            let key = path_key(&path);
            ensure!(
                outputs
                    .insert(key, (unit.id.clone(), hook.phase, index, path))
                    .is_none(),
                "Multiple hooks declare the same output: {output}"
            );
        }
    }
    Ok(outputs)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Hook {
    pub id: String,
    pub label: String,
    pub phase: Phase,
    pub tool: String,
    #[serde(default)]
    pub arguments: Vec<String>,
    #[serde(default = "default_directory")]
    pub directory: String,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    #[serde(default = "required")]
    pub required: bool,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces_image: Option<String>,
}

fn default_directory() -> String {
    "${sourceDir}".into()
}
fn required() -> bool {
    true
}

impl Hook {
    pub fn validate(&self) -> Result<()> {
        crate::text(&self.id, "Hook ID")?;
        crate::text(&self.label, "Hook label")?;
        crate::text(&self.tool, "Hook tool ID")?;
        ensure!(
            !self.tool.contains(['/', '\\', ':']),
            "Hook tool must be a binding ID, not a path"
        );
        ensure!(
            self.arguments.len() <= 256
                && self.environment.len() <= 128
                && self.inputs.len() <= 256
                && self.outputs.len() <= 256,
            "Hook exceeds its argument, environment or file limit"
        );
        ensure!(
            self.timeout_seconds
                .is_none_or(|seconds| (1..=86400).contains(&seconds)),
            "Hook timeout must be between 1 and 86400 seconds"
        );
        ensure!(
            self.required || (self.outputs.is_empty() && self.replaces_image.is_none()),
            "Optional hooks cannot declare outputs or replace images"
        );
        ensure!(
            self.image.is_none() || self.phase == Phase::AfterBuild,
            "Image hooks run after building"
        );
        ensure!(
            self.replaces_image
                .as_ref()
                .is_none_or(|path| self.image.is_some() && self.outputs.contains(path)),
            "Replacement image must name a declared output of an image hook"
        );
        for value in self
            .arguments
            .iter()
            .chain([&self.directory])
            .chain(self.environment.values())
        {
            ensure!(
                value.len() <= 32768 && !value.contains('\0'),
                "Hook argument is too long or contains NUL"
            );
            expand(value, |name| {
                ensure!(
                    [
                        "projectDir",
                        "sourceDir",
                        "buildDir",
                        "configuration",
                        "unit"
                    ]
                    .contains(&name)
                        || (name == "artifact" && self.image.is_some()),
                    "Unknown or unavailable hook variable ${{{name}}}"
                );
                Ok(String::new())
            })?;
        }
        let mut keys = BTreeSet::new();
        for key in self.environment.keys() {
            ensure!(
                !key.is_empty() && !key.contains(['=', '\0']) && !key.eq_ignore_ascii_case("PATH"),
                "Hook environment cannot override PATH or contain invalid names"
            );
            ensure!(
                keys.insert(key.to_ascii_uppercase()),
                "Hook environment names must not differ only by case"
            );
        }
        for path in &self.inputs {
            let path = path.strip_prefix("${buildDir}/").unwrap_or(path);
            crate::portable_path(path)?;
            ensure!(
                !path.contains('$'),
                "Hook inputs must name exact project files or ${{buildDir}}/ files"
            );
        }
        for path in &self.outputs {
            if let Some(relative) = path.strip_prefix("${buildDir}/") {
                output_relative(relative)?;
                ensure!(
                    !relative.contains('$'),
                    "Build hook outputs must be exact paths after ${{buildDir}}/"
                );
            } else {
                ensure!(
                    self.phase == Phase::BeforeConfigure,
                    "Only before-configure hooks can generate project files; use ${{buildDir}}/ for other outputs"
                );
                output_relative(path)?;
                ensure!(
                    !path.contains('$'),
                    "Project hook outputs must be exact project-relative file paths"
                );
            }
        }
        Ok(())
    }
}

fn output_relative(path: &str) -> Result<()> {
    crate::portable_path(path)?;
    ensure!(
        path != "."
            && !path.ends_with('/')
            && !path.split('/').any(|part| part == "." || part.is_empty()),
        "Hook output must name an exact file"
    );
    let normalized = path.to_ascii_lowercase();
    ensure!(
        !normalized.split('/').any(|part| part.starts_with(".bkpt")
            || matches!(part, ".git" | ".va" | ".cmake" | "cmakefiles"))
            && !matches!(
                normalized.as_str(),
                "cmakecache.txt" | "build.ninja" | "makefile"
            ),
        "Hook outputs cannot replace IDE or build bookkeeping"
    );
    Ok(())
}

fn expand(value: &str, mut resolve: impl FnMut(&str) -> Result<String>) -> Result<String> {
    let mut result = String::new();
    let mut rest = value;
    while let Some(index) = rest.find("${") {
        result.push_str(&rest[..index]);
        let variable = &rest[index + 2..];
        let end = variable.find('}').context("Unclosed hook variable")?;
        result.push_str(&resolve(&variable[..end])?);
        rest = &variable[end + 1..];
    }
    result.push_str(rest);
    Ok(result)
}

pub fn generated_project_files(configuration: &Configuration) -> Vec<PathBuf> {
    configuration
        .units
        .iter()
        .flat_map(|unit| &unit.hooks)
        .filter(|hook| hook.phase == Phase::BeforeConfigure)
        .flat_map(|hook| &hook.outputs)
        .filter(|path| !path.starts_with("${buildDir}/"))
        .map(PathBuf::from)
        .collect()
}

pub(crate) struct ProjectLease {
    _lock: File,
}
impl ProjectLease {
    pub fn acquire(root: &Path) -> Result<Self> {
        let directory = root.join(".bkpt");
        cmake_driver::safe_directory(root, &directory)?;
        let path = directory.join("build.lock");
        cmake_driver::regular_or_absent(&path)?;
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        cmake_driver::no_follow(&mut options);
        let lock = options.open(path)?;
        lock.try_lock()
            .context("Another BKPT build operation is using this project")?;
        Ok(Self { _lock: lock })
    }
}

pub(crate) struct Plan {
    hooks: Vec<Resolved>,
    project: PathBuf,
    source: PathBuf,
    build: PathBuf,
    configuration: String,
    unit: String,
    environment: BTreeMap<String, String>,
    pub inputs: BTreeMap<PathBuf, String>,
}
struct Resolved {
    hook: Hook,
    executable: PathBuf,
    outputs: Vec<PathBuf>,
    target: Option<String>,
    generated_inputs: Vec<PathBuf>,
}

#[derive(Default)]
pub(crate) struct Results {
    pub files: BTreeMap<PathBuf, String>,
    pub outputs: BTreeMap<String, PathBuf>,
    pub replacements: BTreeMap<String, PathBuf>,
    pub warnings: Vec<String>,
}

impl Plan {
    pub fn validate_input_locations(&self, builds: &[PathBuf]) -> Result<()> {
        for path in self.inputs.keys() {
            ensure!(
                !builds.iter().any(|build| path.starts_with(build)),
                "Hook inputs produced by a build must use ${{artifact}} or a declared hook output: {}",
                path.display()
            );
        }
        Ok(())
    }
    pub fn validate_artifacts(&self, snapshot: &crate::cmake::Snapshot) -> Result<()> {
        let paths = snapshot
            .targets
            .values()
            .flat_map(|target| &target.artifacts)
            .map(|artifact| {
                cmake_driver::canonical_future(
                    &Path::new(&snapshot.build_root).join(&artifact.path),
                )
            })
            .collect::<Result<Vec<_>>>()?;
        for path in self.output_paths() {
            ensure!(
                !paths.iter().any(|artifact| path == artifact
                    || (cfg!(windows)
                        && path
                            .to_string_lossy()
                            .eq_ignore_ascii_case(&artifact.to_string_lossy()))),
                "Hook output replaces a CMake target artifact; choose a separate output: {}",
                path.display()
            );
        }
        Ok(())
    }
    pub fn output_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.hooks.iter().flat_map(|hook| &hook.outputs)
    }
    pub fn new(
        root: &Path,
        source: &Path,
        build: &Path,
        configuration: &Configuration,
        unit: &BuildUnit,
        local: &LocalBindings,
        environment: &BTreeMap<String, String>,
        generated: &Outputs,
    ) -> Result<Self> {
        let mut plan = Self {
            hooks: Vec::new(),
            project: root.canonicalize()?,
            source: source.canonicalize()?,
            build: cmake_driver::canonical_future(build)?,
            configuration: configuration.id.clone(),
            unit: unit.id.clone(),
            environment: environment.clone(),
            inputs: BTreeMap::new(),
        };
        let mut output_paths = BTreeSet::new();
        let mut dependencies = BTreeSet::new();
        let mut pending = unit.depends_on.clone();
        while let Some(id) = pending.pop() {
            if dependencies.insert(id.clone()) {
                if let Some(unit) = configuration.units.iter().find(|unit| unit.id == id) {
                    pending.extend(unit.depends_on.iter().cloned());
                }
            }
        }
        for (hook_index, hook) in unit.hooks.iter().enumerate() {
            hook.validate()?;
            let executable = crate::service::tool(
                local,
                &configuration.id,
                &unit.id,
                &format!("hook/{}", hook.tool),
            )?
            .canonicalize()?;
            plan.inputs.insert(
                executable.clone(),
                cmake_driver::file_fingerprint(&executable)?,
            );
            let mut generated_inputs = Vec::new();
            for input in &hook.inputs {
                let (base, relative) = if let Some(relative) = input.strip_prefix("${buildDir}/") {
                    (&plan.build, relative)
                } else {
                    (&plan.project, input.as_str())
                };
                let path = cmake_driver::canonical_future(&base.join(relative))?;
                ensure!(
                    path.starts_with(base),
                    "Hook input escapes its declared location: {input}"
                );
                if let Some((producer, phase, index, producer_path)) =
                    generated.get(&path_key(&path))
                {
                    ensure!(
                        (producer == &unit.id
                            && (phase_order(*phase), *index)
                                < (phase_order(hook.phase), hook_index))
                            || dependencies.contains(producer),
                        "Hook {} consumes a generated input before its producer; order the hooks or add a build-unit dependency",
                        hook.label
                    );
                    generated_inputs.push(producer_path.clone());
                } else {
                    plan.inputs
                        .insert(path.clone(), cmake_driver::file_fingerprint(&path)?);
                }
            }
            let outputs = hook
                .outputs
                .iter()
                .map(|output| {
                    let (base, relative) = match output.strip_prefix("${buildDir}/") {
                        Some(relative) => (&plan.build, relative),
                        None => (&plan.project, output.as_str()),
                    };
                    let path = cmake_driver::canonical_future(&base.join(relative))?;
                    ensure!(
                        path.starts_with(base),
                        "Hook output escapes its declared location: {output}"
                    );
                    ensure!(
                        output_paths.insert(path.clone()),
                        "Multiple hooks declare output {output}"
                    );
                    cmake_driver::regular_or_absent(&path)?;
                    Ok(path)
                })
                .collect::<Result<Vec<_>>>()?;
            let target = hook
                .image
                .as_ref()
                .map(|image| {
                    configuration
                        .images
                        .iter()
                        .find(|binding| &binding.image == image && binding.unit == unit.id)
                        .map(|binding| binding.artifact.clone())
                        .context("Hook image is not mapped to this build unit")
                })
                .transpose()?;
            plan.hooks.push(Resolved {
                hook: hook.clone(),
                executable,
                outputs,
                target,
                generated_inputs,
            });
        }
        Ok(plan)
    }

    pub fn validate_selection(&self, build: bool, targets: &[String]) -> Result<()> {
        ensure!(
            !build || !targets.is_empty() || self.hooks.iter().all(|hook| hook.target.is_none()),
            "This unit has image post-processing hooks. Use Build mapped images so each hook receives an explicitly built image."
        );
        Ok(())
    }

    pub async fn run(
        &self,
        phase: Phase,
        operation: &Operation,
        artifacts: &BTreeMap<String, PathBuf>,
        results: &mut Results,
    ) -> Result<()> {
        for resolved in self
            .hooks
            .iter()
            .filter(|resolved| resolved.hook.phase == phase)
        {
            let hook = &resolved.hook;
            let artifact = resolved
                .target
                .as_ref()
                .and_then(|target| artifacts.get(target));
            if resolved.target.is_some() && artifact.is_none() {
                continue;
            }
            ensure!(
                !operation.cancelled.load(Ordering::Acquire),
                "Build cancelled before hook {}",
                hook.label
            );
            verify(&self.inputs)?;
            for path in &resolved.generated_inputs {
                let expected = results.files.get(path).with_context(|| format!("Hook {} needs {}, but its producer did not run in this operation; build that image or unit too", hook.label, path.display()))?;
                cmake_driver::regular_or_absent(path)?;
                ensure!(
                    path.is_file() && path_key(&path.canonicalize()?) == path_key(path),
                    "Generated hook input is missing or moved: {}",
                    path.display()
                );
                let hash = cmake_driver::file_fingerprint(path)?;
                ensure!(
                    expected == &hash,
                    "Generated hook input changed before consumption"
                );
            }
            let replace = |value: &str| {
                expand(value, |name| {
                    Ok(match name {
                        "projectDir" => cmake_driver::display_path(&self.project),
                        "sourceDir" => cmake_driver::display_path(&self.source),
                        "buildDir" => cmake_driver::display_path(&self.build),
                        "configuration" => self.configuration.clone(),
                        "unit" => self.unit.clone(),
                        "artifact" => cmake_driver::display_path(
                            artifact.context("Hook image was not built")?,
                        ),
                        _ => anyhow::bail!("Unknown hook variable {name}"),
                    })
                })
            };
            let mut environment = self.environment.clone();
            let mut paths = vec![
                resolved
                    .executable
                    .parent()
                    .context("Hook executable directory")?
                    .to_owned(),
            ];
            if let Some(path) = environment.remove("PATH") {
                paths.extend(std::env::split_paths(&path));
            }
            environment.insert(
                "PATH".into(),
                std::env::join_paths(paths)?.to_string_lossy().into_owned(),
            );
            for (key, value) in &hook.environment {
                if cfg!(windows) {
                    environment.retain(|other, _| !other.eq_ignore_ascii_case(key));
                }
                environment.insert(key.clone(), replace(value)?);
            }
            let command = CommandSpec {
                executable: resolved.executable.clone(),
                arguments: hook
                    .arguments
                    .iter()
                    .map(|value| replace(value))
                    .collect::<Result<_>>()?,
                directory: PathBuf::from(replace(&hook.directory)?),
                environment,
            };
            command.validate()?;
            let mut previous_outputs = BTreeMap::new();
            for path in &resolved.outputs {
                cmake_driver::regular_or_absent(path)?;
                ensure!(
                    path_key(&cmake_driver::canonical_future(path)?) == path_key(path),
                    "Hook output location changed: {}",
                    path.display()
                );
                ensure!(
                    !artifacts.values().any(|artifact| artifact == path),
                    "Hooks must write a separate output instead of modifying a linked image"
                );
                if path.starts_with(&self.build) && path.exists() {
                    std::fs::remove_file(path)?;
                } else if path.exists() {
                    previous_outputs.insert(
                        path.clone(),
                        (
                            cmake_driver::file_fingerprint(path)?,
                            std::fs::metadata(path)?.modified()?,
                        ),
                    );
                }
            }
            operation
                .output
                .lock()
                .map_err(|_| anyhow::anyhow!("Build output unavailable"))?
                .append(
                    Stream::WorkerDiagnostic,
                    format!("\nHook: {} ({phase:?})\n", hook.label).into_bytes(),
                );
            let outcome = execution::run(
                &operation.worker,
                command,
                RunControl {
                    cancelled: operation.cancelled.clone(),
                    output: operation.output.clone(),
                    timeout: hook
                        .timeout_seconds
                        .map(Duration::from_secs)
                        .unwrap_or(operation.timeout),
                },
            )
            .await?;
            if !outcome.succeeded() {
                let message = format!(
                    "Hook {} failed: {:?}; cancelled={}, timed out={}, cleanup={:?}",
                    hook.label,
                    outcome.status,
                    outcome.cancelled,
                    outcome.timed_out,
                    outcome.cleanup
                );
                // Only ordinary command failures may be optional. Cancellation,
                // timeout and cleanup failures cannot authorize later commands.
                ensure!(
                    !hook.required
                        && !outcome.cancelled
                        && !outcome.timed_out
                        && outcome.output_complete
                        && outcome.cleanup != execution::Cleanup::Failed
                        && matches!(outcome.status, ToolStatus::Exited(_)),
                    "{message}"
                );
                operation
                    .output
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Build output unavailable"))?
                    .append(
                        Stream::WorkerDiagnostic,
                        format!("Warning: {message}\n").into_bytes(),
                    );
                results.warnings.push(message);
            }
            for (index, path) in resolved.outputs.iter().enumerate() {
                cmake_driver::regular_or_absent(path)?;
                ensure!(
                    path.is_file(),
                    "Hook {} did not produce {}",
                    hook.label,
                    path.display()
                );
                ensure!(
                    path_key(&path.canonicalize()?) == path_key(path),
                    "Hook output location changed: {}",
                    path.display()
                );
                results
                    .files
                    .insert(path.clone(), cmake_driver::file_fingerprint(path)?);
                if previous_outputs.get(path).is_some_and(|(hash, modified)| {
                    results.files.get(path) == Some(hash)
                        && std::fs::metadata(path)
                            .and_then(|metadata| metadata.modified())
                            .is_ok_and(|actual| actual == *modified)
                }) {
                    operation
                        .output
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Build output unavailable"))?
                        .append(
                            Stream::WorkerDiagnostic,
                            format!("Generated file unchanged: {}\n", path.display()).into_bytes(),
                        );
                }
                results
                    .outputs
                    .insert(format!("{}/{}", hook.id, index + 1), path.clone());
                if hook.replaces_image.as_ref() == hook.outputs.get(index)
                    && let Some(target) = &resolved.target
                {
                    results.replacements.insert(target.clone(), path.clone());
                }
            }
            verify(&self.inputs)?;
        }
        Ok(())
    }
}

pub(crate) fn verify(inputs: &BTreeMap<PathBuf, String>) -> Result<()> {
    for (path, hash) in inputs {
        ensure!(
            cmake_driver::file_fingerprint(path)? == *hash,
            "Hook input or output changed: {}",
            path.display()
        );
    }
    Ok(())
}
