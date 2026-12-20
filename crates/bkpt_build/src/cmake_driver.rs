// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{
    cmake::{CLIENT_QUERY_FILE, Snapshot},
    execution::{self, CommandSpec, OutputBuffer, RunControl, RunResult, Stream},
};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

pub(crate) const STATE_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CmakeSettings {
    /// CMake evaluates inheritance, includes, macros and conditions itself.
    pub configure_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    pub generator: Option<String>,
    #[serde(default)]
    pub configuration: String,
    #[serde(default)]
    pub cache_variables: BTreeMap<String, String>,
}

impl CmakeSettings {
    pub fn from_provider(provider: &crate::Provider) -> Result<Self> {
        ensure!(
            provider.id == "cmake" && matches!(provider.schema_version, 1 | 2),
            "Unsupported CMake provider version {}",
            provider.schema_version
        );
        if provider.schema_version == 1 {
            ensure!(
                !provider.settings.contains_key("buildPreset")
                    && !provider.settings.contains_key("timeoutSeconds"),
                "Build presets and command timeouts require CMake provider version 2"
            );
        }
        let settings: Self = serde_json::from_value(Value::Object(provider.settings.clone()))?;
        ensure!(
            settings
                .timeout_seconds
                .is_none_or(|seconds| (1..=86_400).contains(&seconds)),
            "Command timeout must be between 1 and 86400 seconds"
        );
        Ok(settings)
    }
}

#[derive(Clone, Debug)]
pub struct CmakeUnit {
    pub source: PathBuf,
    /// Explicit host-local binding, displayed as a preset binaryDir override.
    pub build: PathBuf,
    pub cmake: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub settings: CmakeSettings,
    /// Stable project/configuration/unit + OS identity, never a process ID.
    pub identity: String,
    /// Resolved once in the original project context, even for cached recipes.
    pub tool_source: Option<Arc<crate::cubecli::Resolved>>,
}

pub struct Operation {
    pub worker: PathBuf,
    pub cancelled: Arc<AtomicBool>,
    pub source_changed: Arc<AtomicBool>,
    pub output: Arc<Mutex<OutputBuffer>>,
    pub timeout: Duration,
}

impl Operation {
    async fn run(
        &self,
        unit: &CmakeUnit,
        arguments: Vec<String>,
        output: Arc<Mutex<OutputBuffer>>,
    ) -> Result<RunResult> {
        if let Some(tools) = &unit.tool_source {
            tools.verify()?;
        }
        let arguments = unit.tool_source.as_ref().map_or_else(
            || arguments.clone(),
            |tools| tools.cmake_arguments(arguments.clone()),
        );
        let result = execution::run(
            &self.worker,
            CommandSpec {
                executable: unit.cmake.clone(),
                arguments,
                directory: unit.source.clone(),
                environment: unit.environment.clone(),
            },
            RunControl {
                cancelled: self.cancelled.clone(),
                output,
                timeout: unit
                    .settings
                    .timeout_seconds
                    .map(Duration::from_secs)
                    .unwrap_or(self.timeout),
            },
        )
        .await?;
        if let Some(tools) = &unit.tool_source {
            tools.verify()?;
        }
        Ok(result)
    }

    pub async fn qualify(&self, unit: &CmakeUnit) -> Result<String> {
        let output = Arc::new(Mutex::new(OutputBuffer::new(1024 * 1024)?));
        let result = self
            .run(
                unit,
                vec!["-E".into(), "capabilities".into()],
                output.clone(),
            )
            .await?;
        require_success(&result, "CMake capability check")?;
        let output = output
            .lock()
            .map_err(|_| anyhow::anyhow!("CMake output unavailable"))?;
        ensure!(
            output.dropped_bytes == 0,
            "CMake capability response was truncated"
        );
        let bytes: Vec<_> = output
            .chunks()
            .iter()
            .filter(|chunk| chunk.stream == Stream::Stdout)
            .flat_map(|chunk| chunk.bytes.iter().copied())
            .collect();
        let value: Value =
            serde_json::from_slice(&bytes).context("CMake did not return capability JSON")?;
        let major = value
            .pointer("/version/major")
            .and_then(Value::as_u64)
            .context("Missing CMake version")?;
        let minor = value
            .pointer("/version/minor")
            .and_then(Value::as_u64)
            .context("Missing CMake version")?;
        ensure!(
            (major, minor) >= (3, 31),
            "Native builds require CMake 3.31 or newer"
        );
        ensure!(
            unit.settings.build_preset.is_none() || (major, minor) >= (4, 3),
            "Build presets with a separate machine-local build folder require CMake 4.3 or newer; select a newer CMake tool on this machine"
        );
        if let Some(generator) = &unit.settings.generator {
            ensure!(
                value["generators"]
                    .as_array()
                    .is_some_and(|generators| generators
                        .iter()
                        .any(|item| item["name"].as_str() == Some(generator))),
                "CMake does not support generator {generator}"
            );
        }
        Ok(value
            .pointer("/version/string")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .into())
    }

    /// Holds the build lease through configure, build, reply validation and hashing.
    /// Run this entire operation on a background Tokio service thread.
    pub async fn execute(
        &self,
        unit: &CmakeUnit,
        targets: Option<&[String]>,
    ) -> Result<BuildOutcome> {
        self.execute_checked(unit, targets, None).await
    }

    pub async fn execute_native(
        &self,
        unit: &CmakeUnit,
        targets: Option<&[String]>,
        recipe: &crate::native_cmake::Staged,
    ) -> Result<BuildOutcome> {
        ensure!(
            unit.source.canonicalize()? == recipe.source.canonicalize()?,
            "Native recipe source does not match the staged recipe"
        );
        self.execute_checked(unit, targets, Some(&recipe.prepared))
            .await
    }

    pub(crate) async fn execute_checked(
        &self,
        unit: &CmakeUnit,
        targets: Option<&[String]>,
        native: Option<&crate::native_cmake::Prepared>,
    ) -> Result<BuildOutcome> {
        self.execute_pipeline(unit, targets, native.map(NativeInput::Prepared), None, None, None)
            .await
    }

    pub(crate) async fn execute_project(
        &self,
        unit: &CmakeUnit,
        targets: Option<&[String]>,
        native: Option<&crate::native_cmake::Pending>,
        hooks: &crate::hooks::Plan,
        produced: &BTreeMap<PathBuf, String>,
        project_run: &ProjectRun,
    ) -> Result<BuildOutcome> {
        self.execute_pipeline(
            unit,
            targets,
            native.map(NativeInput::Pending),
            Some(hooks),
            Some(produced),
            Some(project_run),
        )
        .await
    }

    async fn execute_pipeline(
        &self,
        unit: &CmakeUnit,
        targets: Option<&[String]>,
        native: Option<NativeInput<'_>>,
        hooks: Option<&crate::hooks::Plan>,
        produced: Option<&BTreeMap<PathBuf, String>>,
        project_run: Option<&ProjectRun>,
    ) -> Result<BuildOutcome> {
        if !matches!(native, Some(NativeInput::Pending(_))) {
            unit.preflight()?;
        }
        self.qualify(unit).await?;
        let mut lease = BuildLease::acquire(unit)?;
        lease.check_previous_inputs()?;
        lease.mark_dirty()?;
        if lease.taken_over {
            // Says why this build starts with a clean; a poisoned buffer only loses the note.
            match self.output.lock() {
                Ok(mut output) => output.append(
                    Stream::Stdout,
                    b"An earlier project setup configured this build folder. Studio keeps the folder, discards its CMake cache and rebuilds everything in it.\n".to_vec(),
                ),
                Err(error) => log::warn!("The build output could not take the note on the taken-over build folder: {error}"),
            }
        }
        let mut hook_results = crate::hooks::Results::default();
        if let Some(produced) = produced {
            hook_results.files = produced.clone();
        }
        if let Some(hooks) = hooks {
            hooks.validate_selection(targets.is_some(), targets.unwrap_or_default())?;
            hooks
                .run(
                    crate::hooks::Phase::BeforeConfigure,
                    self,
                    &BTreeMap::new(),
                    &mut hook_results,
                )
                .await?;
        }
        if lease
            .linked_artifacts
            .iter()
            .any(|(path, hash)| file_fingerprint(path).map_or(true, |actual| actual != *hash))
        {
            lease.requires_rebuild = true;
            lease.mark_dirty()?;
        }
        let prepared = match &native {
            Some(NativeInput::Pending(pending)) => Some(pending.prepare()?),
            _ => None,
        };
        let native = match &native {
            Some(NativeInput::Prepared(prepared)) => Some(*prepared),
            _ => prepared.as_ref(),
        };
        if let Some(native) = native {
            native.verify_recipe(&unit.source)?;
        }
        let presets_before = preset_inputs(unit)?;
        let mut effective_unit = unit.clone();
        if let Some(configuration) = unit.preset_configuration()? {
            effective_unit.settings.configuration = configuration;
        }
        let unit = &effective_unit;
        unit.preflight()?;
        ensure!(
            preset_inputs(unit)? == presets_before,
            "Preset inputs changed during preflight; inspect again"
        );
        let nonce = nonce();
        let query = unit.build.join(CLIENT_QUERY_FILE);
        safe_directory(&unit.build, query.parent().context("Query directory")?)?;
        write_owned(&query, b"")?;
        write_owned(
            &query.with_file_name("query.json"),
            &serde_json::to_vec(&json!({"requests":[],"client":{"operation":nonce}}))?,
        )?;
        for name in ["cache-v2", "cmakeFiles-v1", "toolchains-v1"] {
            write_owned(&query.with_file_name(name), b"")?;
        }
        let environment_capture = EnvironmentCapture::prepare(unit, &self.worker)?;
        let compile_database_path = unit.build.join("compile_commands.json");
        regular_or_absent(&compile_database_path)?;
        if compile_database_path.exists() {
            fs::remove_file(&compile_database_path)?;
        }
        let mut configure_unit = unit.clone();
        configure_unit
            .environment
            .entry("CMAKE_EXPORT_COMPILE_COMMANDS".into())
            .or_insert_with(|| "ON".into());
        let mut arguments = unit.configure_arguments();
        if lease.fresh_configure {
            arguments.push("--fresh".into());
        }
        arguments.extend(["-C".into(), display_path(&environment_capture.script)]);
        let configured = self
            .run(&configure_unit, arguments, self.output.clone())
            .await?;
        require_success(&configured, "Configure")?;
        let mut build_unit = unit.clone();
        let configured_environment = environment_capture.read()?;
        // Build presets apply their own environment and inheritConfigureEnvironment
        // policy. Injecting the captured configure environment would bypass it.
        if unit.settings.build_preset.is_none() {
            build_unit.environment = configured_environment;
        }
        let (mut snapshot, mut qualification) = read_snapshot(unit, &nonce)?;
        let mut compile_database = qualification.compile_database(&unit.build, &snapshot);
        if let Some(hooks) = hooks {
            hooks.validate_artifacts(&snapshot)?;
        }
        merge_hook_inputs(&mut qualification, hooks, &hook_results)?;
        if let Some(native) = native {
            native.verify_snapshot(&snapshot)?;
            native.verify_inputs()?;
            native.verify_recipe(&unit.source)?;
        }
        build_unit.settings.configuration = snapshot.configuration.clone();
        ensure!(
            preset_inputs(unit)? == presets_before,
            "Preset inputs changed during configure; configure again"
        );
        lease.accept_qualification(&qualification)?;
        lease.qualification = Some(qualification.clone());
        lease.fresh_configure = false;
        lease.mark_dirty()?;
        let mut configured_snapshot = snapshot.clone();
        let mut configured_database = compile_database.clone();
        let result: Result<BuildOutcome> = async {
        let mut artifacts = BTreeMap::new();
        let mut resumable = false;
        let native_receipt = native.cloned().map(Arc::new);
        if let Some(targets) = targets {
            ensure!(
                targets.len() <= 512,
                "Choose at most 512 build image targets"
            );
            for target in targets {
                let (_, artifact) = snapshot.executable_artifact(target)?;
                let path = Path::new(&snapshot.build_root).join(&artifact.path);
                ensure!(
                    canonical_future(&path)?.starts_with(unit.build.canonicalize()?),
                    "CMake output for {target} is outside the selected build directory; change the recipe output directory"
                );
            }
            let needs_clean = lease.requires_rebuild;
            lease.requires_rebuild = true;
            lease.mark_dirty()?;
            if needs_clean {
                let cleaned = self
                    .run(
                        &build_unit,
                        build_unit.build_arguments(&["clean".into()]),
                        self.output.clone(),
                    )
                    .await?;
                require_success(&cleaned, "Clean after interrupted build")?;
            }
            let pre_build_artifacts = artifact_state(&snapshot)?;
            if let Some(hooks) = hooks {
                hooks
                    .run(
                        crate::hooks::Phase::BeforeBuild,
                        self,
                        &BTreeMap::new(),
                        &mut hook_results,
                    )
                    .await?;
                merge_hook_inputs(&mut qualification, Some(hooks), &hook_results)?;
            }
            ensure!(
                artifact_state(&snapshot)? == pre_build_artifacts,
                "Before-build hook changed a linked artifact; hooks must write separate outputs"
            );
            let mut args = build_unit.build_arguments(targets);
            let track_headers = native.is_some_and(|native| native.has_external_includes());
            let header_objects = if track_headers { native_header_objects(unit, &snapshot, native.context("Native recipe")?, targets)? } else { BTreeSet::new() };
            if track_headers && unit.settings.generator.as_deref().is_some_and(|generator| generator.starts_with("Ninja")) {
                args.extend(["--".into(), "-d".into(), "keepdepfile".into()]);
            }
            let previous_headers = if track_headers && unit.build.join(".ninja_deps").is_file() {
                self.header_inputs(unit, &snapshot, Some(&header_objects), false).await?
            } else { BTreeMap::new() };
            let started = std::time::SystemTime::now();
            let built = self.run(&build_unit, args, self.output.clone()).await?;
            require_success(&built, "Build")?;
            // Build systems may regenerate CMake before compiling. Resolve again
            // from that generation; never retain old target-to-output mappings.
            let (next_snapshot, mut next_qualification) = read_snapshot(unit, &nonce)?;
            compile_database = next_qualification.compile_database(&unit.build, &next_snapshot);
            merge_hook_inputs(&mut next_qualification, hooks, &hook_results)?;
            if let Some(native) = native {
                native.verify_snapshot(&next_snapshot)?;
                native.verify_inputs()?;
                native.verify_recipe(&unit.source)?;
            }
            ensure!(
                snapshot.configuration == next_snapshot.configuration,
                "CMake selected a different configuration during the build; configure again"
            );
            ensure!(
                qualification.inputs == next_qualification.inputs,
                "Build inputs changed while compiling; build again before using these images"
            );
            snapshot = next_snapshot;
            configured_snapshot = snapshot.clone();
            configured_database = compile_database.clone();
            if let Some(hooks) = hooks {
                hooks.validate_artifacts(&snapshot)?;
            }
            qualification = next_qualification;
            if track_headers {
                let header_objects = native_header_objects(unit, &snapshot, native.context("Native recipe")?, targets)?;
                let mut headers = self.header_inputs(unit, &snapshot, Some(&header_objects), true).await?;
                let sources = native.context("Native recipe")?.compiled_sources(targets);
                ensure!(sources.iter().all(|source| headers.contains_key(source)), "Build finished, but compiler header dependencies are incomplete. Use Ninja with a compiler that reports dependencies before debugging or programming this image.");
                for (path, hash) in &headers {
                    if let Some(previous) = previous_headers.get(path) {
                        ensure!(previous == hash, "Header changed during the build: {}; build again", path.display());
                    } else if !path.starts_with(&unit.build) {
                        ensure!(fs::metadata(path)?.modified()? <= started, "New header changed during the build: {}; build again", path.display());
                    }
                }
                let roots = native.context("Native recipe")?.header_search_folders()?;
                let directories = header_directories(&roots, &headers)?;
                for directory in directories { headers.insert(directory.clone(), directory_fingerprint(&directory)?); }
                qualification.inputs.extend(headers);
                resumable = true;
            } else if project_run.is_some() && unit.tool_source.is_none()
                && unit.build.join(".ninja_deps").is_file()
            {
                // Collect compiler-reported dependencies at build time only. An
                // incomplete inventory disables reuse, never the build itself.
                match self.restart_inputs(unit, &snapshot, targets, started).await {
                    Ok(inputs) => {
                        for (path, hash) in inputs {
                            qualification.inputs.entry(path).or_insert(hash);
                        }
                        resumable = true;
                    }
                    Err(error) => log::debug!("Build cannot be reused after restart: {error:#}"),
                }
            }
            lease.accept_qualification(&qualification)?;
            let mut linked = BTreeMap::new();
            for target in targets {
                let (_, artifact) = snapshot.executable_artifact(target)?;
                let path = Path::new(&snapshot.build_root)
                    .join(&artifact.path)
                    .canonicalize()
                    .with_context(|| format!("Built output is missing for {target}"))?;
                ensure!(
                    path.starts_with(unit.build.canonicalize()?),
                    "Image {target} is outside its owned build directory; change the recipe's output directory before building here"
                );
                linked.insert(target.clone(), path);
            }
            let linked_hashes = snapshot
                .targets
                .values()
                .flat_map(|target| &target.artifacts)
                .map(|artifact| Path::new(&snapshot.build_root).join(&artifact.path))
                .filter(|path| path.is_file())
                .map(|path| Ok((path.canonicalize()?, file_fingerprint(&path)?)))
                .collect::<Result<BTreeMap<_, _>>>()?;
            // A failed postprocessor may have edited a linked file even if it
            // declared no output. Reconfigure alone cannot make Ninja relink it.
            lease.linked_artifacts = linked_hashes
                .iter()
                .filter(|(path, _)| path.starts_with(&unit.build))
                .map(|(path, hash)| (path.clone(), hash.clone()))
                .collect();
            lease.requires_rebuild = true;
            lease.mark_dirty()?;
            if let Some(hooks) = hooks {
                hooks
                    .run(
                        crate::hooks::Phase::AfterBuild,
                        self,
                        &linked,
                        &mut hook_results,
                    )
                    .await?;
            }
            crate::hooks::verify(&linked_hashes).context(
                "Post-build hook changed a linked image; write a separate replacement output",
            )?;
            merge_hook_inputs(&mut qualification, hooks, &hook_results)?;
            if let Some(native) = native {
                native.verify_inputs()?;
                native.verify_recipe(&unit.source)?;
            }
            check_inputs(&qualification.inputs)?;
            for (target, linked_path) in linked {
                let path = hook_results
                    .replacements
                    .get(&target)
                    .unwrap_or(&linked_path)
                    .clone();
                artifacts.insert(
                    target,
                    BuiltArtifact {
                        fingerprint: fingerprint(&path)?,
                        path,
                        operation: nonce.clone(),
                        state: lease.state.clone(),
                        source_changed: self.source_changed.clone(),
                        auxiliary: false,
                        settings: None,
                        guard: crate::receipt::Guard::Cmake {
                            native: native_receipt.clone(),
                            tool_source: unit.tool_source.clone(),
                        },
                    },
                );
            }
        }
        let mut hook_outputs = BTreeMap::new();
        for (id, path) in hook_results.outputs {
            hook_outputs.insert(
                id,
                BuiltArtifact {
                    path: path.clone(),
                    fingerprint: file_fingerprint(&path)?,
                    auxiliary: true,
                    operation: nonce.clone(),
                    state: lease.state.clone(),
                    source_changed: self.source_changed.clone(),
                    settings: None,
                    guard: crate::receipt::Guard::Cmake {
                        native: native_receipt.clone(),
                        tool_source: unit.tool_source.clone(),
                    },
                },
            );
        }
        if let Some(run) = project_run {
            qualification.project_run = Some(ProjectRun {
                targets: if resumable {
                    artifacts.iter().map(|(name, artifact)| (name.clone(), artifact.fingerprint.clone())).collect()
                } else { BTreeMap::new() },
                ..run.clone()
            });
        }
        lease.qualification = Some(qualification);
        ensure!(
            !self.source_changed.load(Ordering::Acquire),
            "Workspace inputs changed during the operation; build again before using these images"
        );
        check_inputs(
            &lease
                .qualification
                .as_ref()
                .context("Build qualification")?
                .inputs,
        )?;
        lease.verify_state()?;
        if let Some(tools) = &unit.tool_source {
            tools.verify_resolution(self).await?;
        }
        let compile_database = compile_database.checked();
        if hook_results.warnings.is_empty() {
            lease.mark_clean(&nonce, targets.is_some())?;
        } else {
            // Only a build that ran settles an owed clean; a configure does not.
            if targets.is_some() {
                lease.requires_rebuild = false;
            }
            lease.mark_dirty()?;
            artifacts.clear();
            hook_outputs.clear();
        }
        Ok(BuildOutcome {
            snapshot,
            compile_database,
            artifacts,
            hook_outputs,
            warnings: hook_results.warnings,
        })
        }.await;
        result.map_err(|cause| {
            anyhow::Error::new(ConfiguredFailure {
                snapshot: configured_snapshot,
                compile_database: configured_database.checked(),
                cause,
            })
        })
    }

    // Ninja's compiler inventory covers includes. Its build graph separately
    // lists explicit and implicit inputs such as LINK_DEPENDS linker scripts.
    async fn restart_inputs(
        &self,
        unit: &CmakeUnit,
        snapshot: &Snapshot,
        targets: &[String],
        started: std::time::SystemTime,
    ) -> Result<BTreeMap<PathBuf, String>> {
        // Inherited presets can select Ninja without an explicit -G. Use
        // CMake's actual generator for dependency collection only.
        let mut configured = unit.clone();
        if configured.settings.generator.is_none() {
            let bytes = read_bounded(&unit.build.join("CMakeCache.txt"), 4 * 1024 * 1024)?;
            configured.settings.generator = std::str::from_utf8(&bytes)?.lines()
                .find_map(|line| line.strip_prefix("CMAKE_GENERATOR:INTERNAL=")).map(str::to_owned);
        }
        let unit = &configured;
        let mut inputs = self.header_inputs(unit, snapshot, None, true).await?;
        let mut roots = BTreeSet::new();
        for target in snapshot.targets.values().filter(|target| targets.contains(&target.name)) {
            for source in target.sources.iter().filter(|source| source.compile_group_index.is_some() && !source.is_generated) {
                let path = unit.source.join(&source.path).canonicalize()?;
                ensure!(inputs.contains_key(&path), "Missing compiler dependencies for {}", path.display());
            }
            for include in target.compile_groups.iter().flat_map(|group| &group.includes) {
                roots.insert(unit.source.join(&include.path).canonicalize()?);
            }
        }
        for path in inputs.keys() {
            ensure!(fs::metadata(path)?.modified()? <= started, "Dependency changed during build");
        }
        let directories = header_directories(&roots, &inputs)?;
        let mut args = vec!["-t".into(), "inputs".into()];
        args.extend_from_slice(targets);
        let graph = self.ninja_inventory(unit, args).await?;
        let mut budget = 6 * 1024 * 1024;
        for line in graph.lines() {
            let path = unit.build.join(line.trim_matches('"'));
            if path.is_file() {
                let path = path.canonicalize()?;
                if !path.starts_with(&unit.build) {
                    ensure!(fs::metadata(&path)?.modified()? <= started, "Link input changed during build");
                    record_input(&mut inputs, path, &mut budget)?;
                }
            } else {
                ensure!(!Path::new(line.trim_matches('"')).is_absolute(), "Missing Ninja input");
            }
        }
        for path in directories {
            if !path.starts_with(&unit.build) {
                inputs.insert(path.clone(), directory_fingerprint(&path)?);
            }
        }
        Ok(inputs)
    }

    async fn ninja_inventory(&self, unit: &CmakeUnit, arguments: Vec<String>) -> Result<String> {
        ensure!(
            unit.settings
                .generator
                .as_deref()
                .is_some_and(|generator| generator.starts_with("Ninja")),
            "Build finished, but external-header freshness requires Ninja dependency tracking before debugging or programming"
        );
        let cache = read_bounded(&unit.build.join("CMakeCache.txt"), 4 * 1024 * 1024)?;
        let cache = std::str::from_utf8(&cache).context("CMake cache is not UTF-8")?;
        let ninja = cache
            .lines()
            .find_map(|line| {
                line.strip_prefix("CMAKE_MAKE_PROGRAM:FILEPATH=")
                    .or_else(|| line.strip_prefix("CMAKE_MAKE_PROGRAM:UNINITIALIZED="))
            })
            .context("CMake did not report its Ninja executable")?;
        ensure!(
            Path::new(ninja).is_absolute(),
            "Choose an absolute Ninja tool path"
        );
        let output = Arc::new(Mutex::new(OutputBuffer::new(16 * 1024 * 1024)?));
        let result = execution::run(
            &self.worker,
            CommandSpec {
                executable: ninja.into(),
                arguments,
                directory: unit.build.clone(),
                environment: unit.environment.clone(),
            },
            RunControl {
                cancelled: self.cancelled.clone(),
                output: output.clone(),
                timeout: self.timeout,
            },
        )
        .await?;
        require_success(&result, "Compiler dependency inventory")?;
        let output = output
            .lock()
            .map_err(|_| anyhow::anyhow!("Dependency output unavailable"))?;
        ensure!(
            output.dropped_bytes == 0,
            "Compiler dependency inventory was truncated"
        );
        let bytes: Vec<_> = output
            .chunks()
            .iter()
            .filter(|chunk| chunk.stream == Stream::Stdout)
            .flat_map(|chunk| chunk.bytes.iter().copied())
            .collect();
        String::from_utf8(bytes).context("Compiler dependency paths are not UTF-8")
    }

    async fn header_inputs(
        &self,
        unit: &CmakeUnit,
        snapshot: &Snapshot,
        objects: Option<&BTreeSet<PathBuf>>,
        strict: bool,
    ) -> Result<BTreeMap<PathBuf, String>> {
        let text = self.ninja_inventory(unit, vec!["-t".into(), "deps".into()]).await?;
        let mut inputs = BTreeMap::new();
        let mut budget = 6 * 1024 * 1024;
        let mut raw = false;
        let mut selected = false;
        let mut paths = Vec::new();
        for line in text.lines() {
            if let Some((object, _)) = line.rsplit_once(": #deps ") {
                selected = match objects {
                    Some(objects) => objects.contains(&canonical_future(&unit.build.join(object))?),
                    None => line.ends_with("(VALID)"),
                };
                if !selected {
                    continue;
                }
                let depfile = unit.build.join(format!("{object}.d"));
                ensure!(
                    canonical_future(&depfile)?.starts_with(unit.build.canonicalize()?),
                    "Compiler dependency output escaped the build folder"
                );
                raw = depfile.is_file();
                if raw {
                    let data = read_bounded(&depfile, 4 * 1024 * 1024)?;
                    paths.extend(crate::includes::parse_depfile(std::str::from_utf8(&data)?)?);
                }
            } else if selected
                && !raw
                && let Some(path) = line.strip_prefix("    ")
            {
                paths.push(path.to_owned());
            }
        }
        for path in paths {
            let path = Path::new(&snapshot.build_root).join(path);
            if !path.is_file() && !strict {
                continue;
            }
            record_input(&mut inputs, path.canonicalize().with_context(|| format!("Compiler dependency disappeared: {}. Build again; dependency information must be complete before debugging or programming.", path.display()))?, &mut budget)?;
        }
        Ok(inputs)
    }
}

fn header_directories(
    roots: &BTreeSet<PathBuf>,
    headers: &BTreeMap<PathBuf, String>,
) -> Result<BTreeSet<PathBuf>> {
    let mut directories = roots.clone();
    for path in headers.keys() {
        if let Some(parent) = path.parent() { directories.insert(parent.to_path_buf()); }
        for root in roots {
            if let Ok(relative) = path.strip_prefix(root) {
                for search in roots {
                    let candidate = search.join(relative);
                    let Some(mut parent) = candidate.parent() else { continue; };
                    while !parent.is_dir() { parent = parent.parent().context("Include search ancestor")?; }
                    directories.insert(parent.to_path_buf());
                    ensure!(directories.len() <= 32768, "Header search directory inventory is too large");
                }
            }
        }
    }
    Ok(directories)
}

#[cfg(test)]
#[test]
fn nested_header_shadowing_invalidates_the_search_path() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let early = tmp.path().join("early");
    let late = tmp.path().join("late");
    fs::create_dir_all(early.join("board"))?;
    fs::create_dir_all(late.join("board"))?;
    let header = late.join("board/config.h");
    fs::write(&header, "#define OPTION 1")?;
    let directories = header_directories(
        &BTreeSet::from([early.clone(), late]),
        &BTreeMap::from([(header, String::new())]),
    )?;
    let mut hashes = BTreeMap::new();
    for directory in directories {
        hashes.insert(directory.clone(), directory_fingerprint(&directory)?);
    }
    check_inputs(&hashes)?;
    fs::write(early.join("board/config.h"), "#define OPTION 2")?;
    assert!(check_inputs(&hashes).is_err());
    Ok(())
}

fn native_header_objects(
    unit: &CmakeUnit,
    snapshot: &Snapshot,
    native: &crate::native_cmake::Prepared,
    targets: &[String],
) -> Result<BTreeSet<PathBuf>> {
    ensure!(
        unit.settings
            .generator
            .as_deref()
            .is_some_and(|generator| generator.starts_with("Ninja")),
        "Choose Ninja to track external header dependencies for native builds"
    );
    let sources = native.compiled_sources(targets);
    if sources.is_empty() {
        return Ok(BTreeSet::new());
    }
    let selected = native.required_targets(targets);
    let multi = unit.settings.generator.as_deref() == Some("Ninja Multi-Config");
    let roots = snapshot
        .targets
        .values()
        .filter(|target| selected.contains(&target.name))
        .map(|target| {
            crate::compile_context::object_root(snapshot, target, multi)
                .and_then(|path| canonical_future(&path))
        })
        .collect::<Result<Vec<_>>>()?;
    let rows = crate::compile_context::parse_database(&read_bounded(
        &unit.build.join("compile_commands.json"),
        32 * 1024 * 1024,
    )?)?;
    let mut objects = BTreeSet::new();
    let mut covered = BTreeSet::new();
    for row in rows {
        let source = canonical_future(&Path::new(&row.directory).join(&row.file))?;
        if !sources.contains(&source) {
            continue;
        }
        let output = row.output.context("CMake did not export compiler output identities; choose a current CMake version to track external headers")?;
        let output = canonical_future(&Path::new(&row.directory).join(output))?;
        if roots.iter().any(|root| output.starts_with(root)) {
            objects.insert(output);
            covered.insert(source);
        }
    }
    ensure!(
        covered == sources,
        "Compiler output identities are incomplete for the selected images; configure again"
    );
    Ok(objects)
}

fn artifact_state(snapshot: &Snapshot) -> Result<BTreeMap<PathBuf, Option<String>>> {
    snapshot
        .targets
        .values()
        .flat_map(|target| &target.artifacts)
        .map(|artifact| {
            let path = canonical_future(&Path::new(&snapshot.build_root).join(&artifact.path))?;
            let hash = if path.exists() {
                Some(file_fingerprint(&path)?)
            } else {
                None
            };
            Ok((path, hash))
        })
        .collect()
}

enum NativeInput<'a> {
    Prepared(&'a crate::native_cmake::Prepared),
    Pending(&'a crate::native_cmake::Pending),
}

fn merge_hook_inputs(
    qualification: &mut Qualification,
    hooks: Option<&crate::hooks::Plan>,
    results: &crate::hooks::Results,
) -> Result<()> {
    if let Some(hooks) = hooks {
        crate::hooks::verify(&hooks.inputs)?;
        for (path, hash) in &hooks.inputs {
            qualification.inputs.insert(path.clone(), hash.clone());
        }
    }
    crate::hooks::verify(&results.files)?;
    for (path, hash) in &results.files {
        if let Some(previous) = qualification.inputs.get(path) {
            ensure!(
                previous == hash,
                "Generated build input changed after configuration: {}",
                path.display()
            );
        }
        qualification.inputs.insert(path.clone(), hash.clone());
    }
    ensure!(
        qualification.inputs.len() <= 32768,
        "Too many qualified build inputs"
    );
    Ok(())
}

impl CmakeUnit {
    fn preset_configuration(&self) -> Result<Option<String>> {
        let Some(build_preset) = &self.settings.build_preset else {
            return Ok(None);
        };
        let mut presets = BTreeMap::new();
        let mut bytes_left = 8 * 1024 * 1024;
        for (path, hash) in preset_inputs(self)? {
            if hash == "absent" {
                continue;
            }
            let bytes = read_bounded(&path, bytes_left)?;
            bytes_left = bytes_left.saturating_sub(bytes.len());
            let document: Value = serde_json::from_slice(&bytes)?;
            if let Some(values) = document["buildPresets"].as_array() {
                for value in values {
                    let name = value["name"].as_str().context("Build preset name")?;
                    ensure!(
                        presets.insert(name.to_owned(), value.clone()).is_none(),
                        "Duplicate build preset {name}"
                    );
                    ensure!(presets.len() <= 1024, "Too many build presets");
                }
            }
        }
        let configure = crate::imports::preset_field(&presets, build_preset, "configurePreset")?
            .context("Build preset is missing its configurePreset association")?;
        ensure!(
            self.settings.configure_preset.as_deref() == Some(configure.as_str()),
            "Build preset {build_preset} uses configure preset {configure}; select that configure preset"
        );
        if !self.settings.configuration.is_empty() {
            return Ok(None);
        }
        let configuration = crate::imports::preset_field(&presets, build_preset, "configuration")?;
        ensure!(
            configuration
                .as_ref()
                .is_none_or(|value| !value.contains('$')),
            "This build preset's configuration uses a macro; enter the exact CMake configuration explicitly"
        );
        Ok(configuration)
    }

    pub fn preflight(&self) -> Result<()> {
        self.validate()?;
        self.preset_configuration()?;
        let source = self.source.canonicalize()?;
        let build = canonical_future(&self.build)?;
        let nested_recipe =
            source.starts_with(&build) && crate::native_cmake::owns_nested_recipe(self)?;
        ensure!(
            !source.starts_with(&build) || nested_recipe,
            "Build directory must not contain source directory"
        );
        let state = build.join(".bkpt-build.json");
        if state.exists() {
            let value: Value = serde_json::from_slice(&read_bounded(&state, STATE_LIMIT)?)?;
            folder_claim(&value["identity"], &build_identity(self)?)?;
            if let Some(qualification) = value.get("qualification").filter(|value| !value.is_null())
            {
                let qualification: Qualification = serde_json::from_value(qualification.clone())?;
                check_inputs(&qualification.guarded_inputs)
                    .context("Toolchain inputs changed; choose fresh build folders")?;
            }
        } else if build.exists() {
            for entry in fs::read_dir(&build)? {
                let path = entry?.path();
                if nested_recipe && path == source {
                    continue;
                }
                ensure!(
                    path.file_name()
                        .is_some_and(|name| name == ".bkpt-build.lock"),
                    "Choose an empty build directory; BKPT will not adopt a nonempty folder"
                );
                regular_or_absent(&path)?;
            }
        }
        preset_inputs(self)?;
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        crate::text(&self.identity, "Build identity")?;
        ensure!(
            self.settings.build_preset.is_none() || self.settings.configure_preset.is_some(),
            "Select the configure preset associated with this build preset"
        );
        ensure!(
            self.settings
                .timeout_seconds
                .is_none_or(|seconds| (1..=86_400).contains(&seconds)),
            "Command timeout must be between 1 and 86400 seconds"
        );
        ensure!(
            self.source.is_absolute() && self.source.join("CMakeLists.txt").is_file(),
            "Choose a CMake source directory containing CMakeLists.txt"
        );
        ensure!(
            self.build.is_absolute(),
            "Choose an absolute host-local build directory"
        );
        ensure!(
            self.settings.cache_variables.len() <= 4096,
            "Too many CMake cache variables"
        );
        for (key, value) in &self.settings.cache_variables {
            ensure!(
                !key.is_empty() && !key.contains(['=', '\0', '\n', '\r']),
                "Invalid CMake cache variable name"
            );
            ensure!(
                !value.contains(['\0', '\n', '\r']),
                "CMake cache values cannot contain NUL or newlines"
            );
        }
        Ok(())
    }

    pub fn configure_arguments(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(preset) = &self.settings.configure_preset {
            args.extend(["--preset".into(), preset.clone()]);
        }
        args.extend([
            "-S".into(),
            display_path(&self.source),
            "-B".into(),
            display_path(&self.build),
        ]);
        if let Some(generator) = &self.settings.generator {
            args.extend(["-G".into(), generator.clone()]);
        }
        args.extend(
            self.settings
                .cache_variables
                .iter()
                .map(|(key, value)| format!("-D{key}={value}")),
        );
        args
    }

    pub fn build_arguments(&self, targets: &[String]) -> Vec<String> {
        let mut args = vec!["--build".into(), display_path(&self.build)];
        if let Some(preset) = &self.settings.build_preset {
            args.extend(["--preset".into(), preset.clone()]);
        }
        if !self.settings.configuration.is_empty() {
            args.extend(["--config".into(), self.settings.configuration.clone()]);
        }
        if !targets.is_empty() {
            args.push("--target".into());
            args.extend(targets.iter().cloned());
        }
        args
    }
}

#[derive(Debug)]
pub struct BuildOutcome {
    pub snapshot: Snapshot,
    pub compile_database: crate::compile_context::Database,
    /// Empty for configure-only operations. A codemodel alone is never a receipt.
    pub artifacts: BTreeMap<String, BuiltArtifact>,
    pub hook_outputs: BTreeMap<String, BuiltArtifact>,
    pub warnings: Vec<String>,
}

#[derive(Debug)]
pub struct ConfiguredFailure {
    pub snapshot: Snapshot,
    pub compile_database: crate::compile_context::Database,
    cause: anyhow::Error,
}

impl std::fmt::Display for ConfiguredFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Build did not complete after configure")
    }
}

impl std::error::Error for ConfiguredFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

pub use crate::receipt::BuiltArtifact;

fn require_success(result: &RunResult, operation: &str) -> Result<()> {
    ensure!(
        result.succeeded(),
        "{operation} did not complete: {:?}; cancelled={}, timed out={}, complete output={}, cleanup={:?}",
        result.status,
        result.cancelled,
        result.timed_out,
        result.output_complete,
        result.cleanup
    );
    Ok(())
}

struct BuildLease {
    _lock: File,
    state: PathBuf,
    identity: Value,
    qualification: Option<Qualification>,
    requires_rebuild: bool,
    /// Another project setup configured the folder; this one rebuilds it.
    taken_over: bool,
    /// The cache holds settings of the earlier setup, which a plain configure
    /// would keep. Owed until one configure succeeds, across failed attempts.
    fresh_configure: bool,
    linked_artifacts: BTreeMap<PathBuf, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Qualification {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_run: Option<ProjectRun>,
    generator: Value,
    toolchains: Value,
    pub(crate) inputs: BTreeMap<PathBuf, String>,
    guarded_inputs: BTreeMap<PathBuf, String>,
    #[serde(default)]
    recipe_inputs: BTreeMap<PathBuf, String>,
    #[serde(default)]
    intermediate_strategy: String,
}

/// Bind each unit's clean state to the same project invocation. A configure
/// operation has no targets, even if an older ELF remains in the directory.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ProjectRun {
    batch: String,
    settings: String,
    targets: BTreeMap<String, String>,
}

impl ProjectRun {
    pub(crate) fn new(project: &crate::BuildProject, configuration: &str, local: &crate::LocalBindings) -> Result<Self> {
        let config = project.configurations.iter().find(|item| item.id == configuration).context("Unknown configuration")?;
        let tools: BTreeMap<_, _> = local.tools.iter().filter(|(key, _)| {
            matches!(key.rsplit('/').next(), Some("cmake" | "ninja" | "compiler_c" | "compiler_cxx"))
        }).collect();
        let bytes = serde_json::to_vec(&(&tools, &project.id, &project.processors, &project.images, &project.include_settings,
            config, &local.include_roots, local.build_directories.get(configuration)))?;
        Ok(Self { batch: nonce(), settings: format!("{:x}", Sha256::digest(bytes)), targets: BTreeMap::new() })
    }
}

impl Qualification {
    fn compile_database(
        &self,
        build: &Path,
        snapshot: &Snapshot,
    ) -> crate::compile_context::Database {
        crate::compile_context::Database::capture(
            build,
            &self.generator,
            &self.toolchains,
            &self.intermediate_strategy,
            &self.recipe_inputs,
            snapshot,
        )
    }
}

struct EnvironmentCapture {
    script: PathBuf,
    destination: PathBuf,
}

impl EnvironmentCapture {
    fn prepare(unit: &CmakeUnit, worker: &Path) -> Result<Self> {
        let directory = unit.build.join(".bkpt-cmake");
        safe_directory(&unit.build, &directory)?;
        let script = directory.join("environment.cmake");
        let destination = directory.join("environment.json");
        regular_or_absent(&destination)?;
        if destination.exists() {
            fs::remove_file(&destination)?;
        }
        let capture = Self {
            script,
            destination,
        };
        let contents = format!(
            "# SPDX-License-Identifier: GPL-3.0-or-later\nexecute_process(COMMAND {} {} {} RESULT_VARIABLE bkpt_environment_result)\nif(NOT bkpt_environment_result EQUAL 0)\nmessage(FATAL_ERROR \"Cannot capture preset environment for build\")\nendif()\n",
            cmake_literal(&display_path(worker)),
            cmake_literal(execution::ENVIRONMENT_ARGUMENT),
            cmake_literal(&display_path(&capture.destination))
        );
        if !capture.script.exists()
            || read_bounded(&capture.script, 1024 * 1024)? != contents.as_bytes()
        {
            write_owned(&capture.script, contents.as_bytes())?;
        }
        Ok(capture)
    }
    fn read(&self) -> Result<BTreeMap<String, String>> {
        let environment = serde_json::from_slice(&read_bounded(&self.destination, 1024 * 1024)?)
            .context("CMake did not capture its effective environment")?;
        fs::remove_file(&self.destination).context("Cannot remove temporary CMake environment")?;
        Ok(environment)
    }
}
impl Drop for EnvironmentCapture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.destination)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("Could not remove temporary CMake environment: {error}");
        }
    }
}

pub(crate) fn cmake_literal(value: &str) -> String {
    let mut delimiter = "=".to_owned();
    while value.contains(&format!("]{delimiter}]")) {
        delimiter.push('=');
    }
    format!("[{delimiter}[{value}]{delimiter}]")
}

/// What differs between the setup that configured a build folder and the
/// one asking for it now, in the words Setup uses.
fn identity_changes(saved: &Value, current: &Value) -> Vec<&'static str> {
    const PARTS: [(&str, &str); 8] = [
        ("binding", "project setup"),
        ("source", "source folder"),
        ("build", "build folder path"),
        ("cmake", "CMake executable"),
        ("generator", "generator"),
        ("preset", "configure preset"),
        ("toolchain", "compiler or toolchain file"),
        ("toolSource", "tool source"),
    ];
    let mut changed: Vec<&'static str> = PARTS
        .iter()
        .filter(|(key, _)| saved.get(key) != current.get(key))
        .map(|(_, name)| *name)
        .collect();
    let unnamed = |identity: &Value| -> BTreeMap<String, Value> {
        identity
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| !PARTS.iter().any(|(part, _)| part == key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    };
    if unnamed(saved) != unnamed(current) {
        changed.push("build setup");
    }
    changed
}

/// A folder that differs only in the ID of the setup that configured it is
/// the same build: same source, folder, CMake, preset and compilers. The ID
/// changes when settings are recreated or a newer Studio writes it another
/// way, and nothing in the CMake cache depends on it, so the folder is taken
/// over, configured from an empty cache and rebuilt instead of refused, so
/// no setting of the earlier setup survives. Two units of one project never share
/// a folder (`validate_output_bindings`); two projects that name the same
/// source and folder take it from each other, each with a full rebuild.
fn takes_over(changed: &[&str]) -> bool {
    changed == ["project setup"]
}

/// Whether the unit may use a folder stamped `saved`, and if so whether it
/// takes the folder over from another setup.
fn folder_claim(saved: &Value, current: &Value) -> Result<bool> {
    ensure!(
        saved.is_object(),
        "Build ownership metadata is damaged; choose a new build folder"
    );
    let changed = identity_changes(saved, current);
    let taken_over = takes_over(&changed);
    ensure!(
        changed.is_empty() || taken_over,
        "This build folder was configured with a different {}. Use a new build folder so its CMake cache is not reused; the folder is left as it is",
        changed.join(", ")
    );
    Ok(taken_over)
}

#[cfg(test)]
#[test]
fn a_refused_build_folder_says_what_changed_since_it_was_configured() {
    let saved = json!({"schemaVersion": 1, "binding": "tank/debug/firmware/windows", "cmake": "C:/cmake-4.0/cmake.exe", "preset": "debug", "toolchain": {"CMAKE_C_COMPILER": "gcc-13"}});
    assert!(identity_changes(&saved, &saved.clone()).is_empty());
    let mut current = saved.clone();
    current["binding"] = "tank/import-1/main/windows".into();
    assert_eq!(identity_changes(&saved, &current), ["project setup"]);
    assert!(takes_over(&identity_changes(&saved, &current)), "a setup recreated over the same build keeps its folder");
    assert!(!takes_over(&identity_changes(&saved, &saved)));
    current["cmake"] = "C:/cmake-4.3/cmake.exe".into();
    current["toolchain"]["CMAKE_C_COMPILER"] = "gcc-14".into();
    current["toolSource"] = json!({"kind": "cube"});
    assert_eq!(
        identity_changes(&saved, &current),
        ["project setup", "CMake executable", "compiler or toolchain file", "tool source"]
    );
    assert!(!takes_over(&identity_changes(&saved, &current)), "a changed compiler never reuses the cache");
    let refusal = folder_claim(&saved, &current).err().map(|error| error.to_string()).unwrap_or_default();
    assert!(refusal.contains("different project setup, CMake executable"), "{refusal}");
    let mut newer = saved.clone();
    newer["schemaVersion"] = 2.into();
    assert_eq!(identity_changes(&saved, &newer), ["build setup"], "a difference this version cannot name is still refused");
    assert!(!takes_over(&identity_changes(&saved, &newer)));
    newer["binding"] = "tank/import-1/main/windows".into();
    assert_eq!(identity_changes(&saved, &newer), ["project setup", "build setup"]);
    assert!(matches!(folder_claim(&saved, &newer), Err(_)), "a stamp of another version is never taken over");
    assert!(matches!(folder_claim(&saved, &saved), Ok(false)));
    let mut recreated = saved.clone();
    recreated["binding"] = "tank/import-1/main/windows".into();
    assert!(matches!(folder_claim(&saved, &recreated), Ok(true)));
    let damaged = folder_claim(&Value::Null, &saved).err().map(|error| error.to_string()).unwrap_or_default();
    assert!(damaged.contains("damaged"), "{damaged}");
}

fn build_identity(unit: &CmakeUnit) -> Result<Value> {
    let source = unit.source.canonicalize()?;
    let build = canonical_future(&unit.build)?;
    let toolchain: BTreeMap<_, _> = unit
        .settings
        .cache_variables
        .iter()
        .filter(|(key, _)| {
            matches!(
                key.as_str(),
                "CMAKE_TOOLCHAIN_FILE"
                    | "CMAKE_C_COMPILER"
                    | "CMAKE_CXX_COMPILER"
                    | "CMAKE_ASM_COMPILER"
                    | "CMAKE_SYSTEM_NAME"
                    | "CMAKE_SYSTEM_PROCESSOR"
                    | "CMAKE_MAKE_PROGRAM"
            )
        })
        .collect();
    let mut identity = json!({"schemaVersion":1,"binding":unit.identity,"source":source,"build":build,"cmake":unit.cmake.canonicalize()?,"generator":unit.settings.generator,"preset":unit.settings.configure_preset,"toolchain":toolchain});
    if let Some(tools) = &unit.tool_source {
        identity["toolSource"] = tools.identity();
    }
    Ok(identity)
}

impl BuildLease {
    fn acquire(unit: &CmakeUnit) -> Result<Self> {
        fs::create_dir_all(&unit.build)?;
        let build = unit.build.canonicalize()?;
        let source = unit.source.canonicalize()?;
        let nested_recipe =
            source.starts_with(&build) && crate::native_cmake::owns_nested_recipe(unit)?;
        ensure!(
            !source.starts_with(&build) || nested_recipe,
            "Build directory must not contain the source directory"
        );
        let state = build.join(".bkpt-build.json");
        if !state.exists() {
            for entry in fs::read_dir(&build)? {
                let path = entry?.path();
                if nested_recipe && path == source {
                    continue;
                }
                ensure!(
                    path.file_name()
                        .is_some_and(|name| name == ".bkpt-build.lock"),
                    "Choose an empty build directory; BKPT will not adopt a nonempty folder"
                );
                regular_or_absent(&path)?;
            }
        }
        let path = build.join(".bkpt-build.lock");
        regular_or_absent(&path)?;
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        no_follow(&mut options);
        let lock = options.open(&path)?;
        lock.try_lock()
            .context("This build directory is already in use by another BKPT operation")?;
        let identity = build_identity(unit)?;
        let mut qualification = None;
        let mut requires_rebuild = false;
        let mut taken_over = false;
        let mut fresh_configure = false;
        let mut linked_artifacts = BTreeMap::new();
        if state.exists() {
            let previous: Value = serde_json::from_slice(&read_bounded(&state, STATE_LIMIT)?)
                .context("Build ownership metadata is damaged; choose a new build directory")?;
            taken_over = folder_claim(&previous["identity"], &identity)?;
            fresh_configure = taken_over
                || previous
                    .get("freshConfigure")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            requires_rebuild = taken_over
                || previous
                    .get("requiresRebuild")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            // Nothing the earlier setup linked counts as built by this one. Its
            // qualification stays, so a compiler CMake resolves differently is
            // still refused after configure.
            if !taken_over {
                match previous.get("linkedArtifacts") {
                    Some(value) => {
                        linked_artifacts = serde_json::from_value(value.clone())
                            .context("Linked artifact records are damaged; choose fresh build folders")?;
                    }
                    None => requires_rebuild = true,
                }
            }

            qualification = previous
                .get("qualification")
                .filter(|value| !value.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .context("Build qualification is damaged; choose a new directory")?;
        } else {
            for entry in fs::read_dir(&build)? {
                let entry = entry?.path();
                ensure!(
                    entry == path || nested_recipe && entry == source,
                    "Build directory changed while acquiring ownership; choose an empty folder"
                );
            }
        }
        Ok(Self {
            _lock: lock,
            state,
            identity,
            qualification,
            requires_rebuild,
            taken_over,
            fresh_configure,
            linked_artifacts,
        })
    }

    fn verify_state(&self) -> Result<()> {
        let value: Value = serde_json::from_slice(&read_bounded(&self.state, STATE_LIMIT)?)?;
        ensure!(
            value["identity"] == self.identity && value["requiresConfigure"] == true,
            "Build ownership metadata changed during the operation"
        );
        Ok(())
    }
    fn mark_dirty(&mut self) -> Result<()> {
        self.save_state(true, "")
    }
    fn mark_clean(&mut self, operation: &str, built: bool) -> Result<()> {
        if built {
            self.requires_rebuild = false;
        }
        self.save_state(false, operation)
    }
    fn save_state(&self, dirty: bool, operation: &str) -> Result<()> {
        let bytes = serde_json::to_vec(
            &json!({"identity":self.identity,"requiresConfigure":dirty,"requiresRebuild":self.requires_rebuild,"freshConfigure":self.fresh_configure,"linkedArtifacts":self.linked_artifacts,"lastSuccessfulOperation":operation,"qualification":self.qualification}),
        )?;
        ensure!(
            bytes.len() <= STATE_LIMIT,
            "Build qualification exceeds its storage limit"
        );
        write_owned(&self.state, &bytes)
    }
    fn check_previous_inputs(&self) -> Result<()> {
        if let Some(previous) = &self.qualification {
            check_inputs(&previous.guarded_inputs).context("Toolchain inputs changed; choose fresh build folders to avoid reusing an incompatible CMake cache")?;
        }
        Ok(())
    }
    fn accept_qualification(&self, current: &Qualification) -> Result<()> {
        if let Some(previous) = &self.qualification {
            ensure!(
                previous.generator == current.generator
                    && previous.toolchains == current.toolchains,
                "CMake resolved a different generator or compiler; choose a fresh build folder"
            );
        }
        Ok(())
    }
}

/// Reopen an owned local build without configuring CMake or running project code.
/// A cached path alone is never authority to launch or program an image.
pub(crate) fn reopen(
    mut unit: CmakeUnit,
    native: Option<crate::native_cmake::Prepared>,
    targets: &[&str],
    run: &ProjectRun,
    batch: &mut Option<String>,
    changed: Arc<AtomicBool>,
) -> Result<BuildOutcome> {
    let state = unit.build.join(".bkpt-build.json");
    let saved: Value = serde_json::from_slice(&read_bounded(&state, STATE_LIMIT)?)?;
    ensure!(saved["requiresConfigure"] == false && saved["requiresRebuild"] == false
        && saved["identity"] == build_identity(&unit)?, "Build ownership or configuration changed");
    let operation = saved["lastSuccessfulOperation"].as_str().filter(|value| !value.is_empty())
        .context("No successful build")?;
    let qualification: Qualification = serde_json::from_value(saved["qualification"].clone())?;
    let previous = qualification.project_run.as_ref().context("No project build record")?;
    ensure!(previous.settings == run.settings, "Build settings changed");
    ensure!(*batch.get_or_insert_with(|| previous.batch.clone()) == previous.batch, "Build units came from different runs");
    if let Some(configuration) = unit.preset_configuration()? {
        unit.settings.configuration = configuration;
    }
    check_inputs(&qualification.recipe_inputs)?;
    check_inputs(&qualification.inputs)?;
    let (snapshot, current) = read_snapshot(&unit, operation)?;
    ensure!(current.generator == qualification.generator && current.toolchains == qualification.toolchains
        && current.inputs.iter().all(|(path, hash)| qualification.inputs.get(path) == Some(hash)),
        "Build inputs changed since compilation");
    let native = native.map(Arc::new);
    if let Some(recipe) = &native {
        recipe.verify_recipe(&unit.source)?;
        recipe.verify_snapshot(&snapshot)?;
    }
    let linked: BTreeMap<PathBuf, String> = serde_json::from_value(saved["linkedArtifacts"].clone())?;
    let mut artifacts = BTreeMap::new();
    for &target in targets {
        let (_, output) = snapshot.executable_artifact(target)?;
        let path = Path::new(&snapshot.build_root).join(&output.path).canonicalize()?;
        ensure!(path.starts_with(&unit.build), "Image outside selected build folder");
        let fingerprint = linked.get(&path).context("Target was not linked")?.clone();
        ensure!(previous.targets.get(target) == Some(&fingerprint), "Target was not built in this operation");
        ensure!(file_fingerprint(&path)? == fingerprint, "Linked image changed");
        let artifact = BuiltArtifact {
            path, fingerprint, operation: operation.into(), state: state.clone(), source_changed: changed.clone(),
            auxiliary: false, settings: None,
            guard: crate::receipt::Guard::Cmake { native: native.clone(), tool_source: None },
        };
        artifacts.insert(target.to_owned(), artifact);
    }
    let compile_database = qualification.compile_database(&unit.build, &snapshot).checked();
    Ok(BuildOutcome { snapshot, compile_database, artifacts, hook_outputs: BTreeMap::new(), warnings: Vec::new() })
}

fn read_snapshot(unit: &CmakeUnit, nonce: &str) -> Result<(Snapshot, Qualification)> {
    let reply = unit.build.join(".cmake/api/v1/reply").canonicalize()?;
    ensure!(
        reply.starts_with(unit.build.canonicalize()?),
        "CMake reply escaped build directory"
    );
    let mut indices = Vec::new();
    for (index, entry) in fs::read_dir(&reply)?.take(16385).enumerate() {
        ensure!(
            index < 16384,
            "CMake reply directory exceeds its entry limit"
        );
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("index-") && name.to_string_lossy().ends_with(".json")
        {
            indices.push(entry.path());
        }
    }
    indices.sort();
    let index = read_bounded(
        indices
            .last()
            .context("Configure produced no File API index")?,
        8 * 1024 * 1024,
    )?;
    let value: Value = serde_json::from_slice(&index)?;
    ensure!(
        value
            .pointer("/reply/client-bkpt/query.json/client/operation")
            .and_then(Value::as_str)
            == Some(nonce),
        "CMake reply predates this configure operation"
    );
    let cmake = value
        .pointer("/cmake/paths/cmake")
        .and_then(Value::as_str)
        .context("Missing CMake executable identity")?;
    ensure!(
        Path::new(cmake).canonicalize()? == unit.cmake.canonicalize()?,
        "CMake reply came from a different executable"
    );
    if let Some(generator) = &unit.settings.generator {
        ensure!(
            value
                .pointer("/cmake/generator/name")
                .and_then(Value::as_str)
                == Some(generator),
            "CMake selected a different generator"
        );
    }
    let mut configuration = unit.settings.configuration.clone();
    if configuration.is_empty() {
        let load = |key: &str| -> Result<Value> {
            let name = value["reply"]["client-bkpt"][key]["jsonFile"]
                .as_str()
                .context("Missing CMake reply filename")?;
            ensure!(
                !name.contains(['/', '\\', ':']) && name.ends_with(".json"),
                "Invalid CMake reply filename"
            );
            let path = reply.join(name).canonicalize()?;
            ensure!(
                path.parent() == Some(reply.as_path()),
                "CMake reply escaped its directory"
            );
            Ok(serde_json::from_slice(&read_bounded(
                &path,
                8 * 1024 * 1024,
            )?)?)
        };
        let model = load("codemodel-v2")?;
        let configurations = model["configurations"]
            .as_array()
            .context("Missing CMake configurations")?;
        if configurations.len() == 1 {
            configuration = configurations[0]["name"]
                .as_str()
                .context("CMake configuration name")?
                .into();
        } else {
            let cache = load("cache-v2")?;
            configuration = cache["entries"]
                .as_array()
                .and_then(|entries| {
                    entries
                        .iter()
                        .find(|entry| entry["name"] == "CMAKE_DEFAULT_BUILD_TYPE")
                })
                .and_then(|entry| entry["value"].as_str())
                .filter(|value| !value.is_empty())
                .with_context(|| {
                    format!(
                        "Choose a CMake configuration; available: {}",
                        configurations
                            .iter()
                            .filter_map(|configuration| configuration["name"].as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?
                .into();
        }
    }
    let snapshot = Snapshot::read(&index, &configuration, |name, limit| {
        let path = reply.join(name);
        ensure!(
            path.canonicalize()?.parent() == Some(reply.as_path()),
            "CMake reply reference escaped its directory"
        );
        read_bounded(&path, limit)
    })?;
    ensure!(
        Path::new(&snapshot.source_root).canonicalize()? == unit.source.canonicalize()?
            && Path::new(&snapshot.build_root).canonicalize()? == unit.build.canonicalize()?,
        "CMake reply roots do not match the selected project and build directory"
    );
    let qualification = qualify_reply(unit, &value, &reply, &snapshot)?;
    Ok((snapshot, qualification))
}

fn qualify_reply(
    unit: &CmakeUnit,
    index: &Value,
    reply: &Path,
    snapshot: &Snapshot,
) -> Result<Qualification> {
    let object = |key: &str, kind: &str, major: u64| -> Result<Value> {
        let reference = &index["reply"]["client-bkpt"][key];
        ensure!(
            reference["kind"] == kind && reference["version"]["major"].as_u64() == Some(major),
            "Missing or unsupported CMake {kind} reply"
        );
        let name = reference["jsonFile"]
            .as_str()
            .context("Missing reply filename")?;
        ensure!(
            !name.contains(['/', '\\', ':']) && name.ends_with(".json"),
            "Invalid reply filename"
        );
        let value: Value =
            serde_json::from_slice(&read_bounded(&reply.join(name), 8 * 1024 * 1024)?)?;
        ensure!(
            value["kind"] == kind && value["version"]["major"].as_u64() == Some(major),
            "CMake object identity mismatch"
        );
        Ok(value)
    };
    let cache = object("cache-v2", "cache", 2)?;
    let files = object("cmakeFiles-v1", "cmakeFiles", 1)?;
    let toolchains = object("toolchains-v1", "toolchains", 1)?;
    if let Some(tools) = &unit.tool_source {
        tools.verify_compilers(&toolchains["toolchains"])?;
        tools.verify_build_program(&cache, &index["cmake"]["generator"])?;
    }
    let mut inputs = BTreeMap::new();
    let mut guarded_inputs = BTreeMap::new();
    let mut budget = 6 * 1024 * 1024;
    for input in files["inputs"]
        .as_array()
        .context("Missing CMake input inventory")?
    {
        if input["isGenerated"] == true || input["isCMake"] == true {
            continue;
        }
        let path = unit
            .source
            .join(input["path"].as_str().context("Invalid CMake input path")?)
            .canonicalize()?;
        record_input(&mut inputs, path.clone(), &mut budget)?;
    }
    let mut recipe_inputs = inputs.clone();
    for target in snapshot.targets.values() {
        for source in &target.sources {
            if source.is_generated {
                continue;
            }
            let path = unit.source.join(&source.path);
            if path.is_file() {
                record_input(&mut inputs, path.canonicalize()?, &mut budget)?;
            }
        }
    }
    for entry in cache["entries"]
        .as_array()
        .context("Missing CMake cache entries")?
    {
        if entry["name"] == "CMAKE_TOOLCHAIN_FILE" {
            let value = entry["value"].as_str().context("Invalid toolchain path")?;
            let path = if unit.build.join(value).is_file() {
                unit.build.join(value)
            } else {
                unit.source.join(value)
            }
            .canonicalize()?;
            record_input(&mut inputs, path.clone(), &mut budget)?;
            guarded_inputs.insert(path.clone(), inputs[&path].clone());
            recipe_inputs.insert(path.clone(), inputs[&path].clone());
        }
    }
    for (path, hash) in preset_inputs(unit)? {
        recipe_inputs.insert(path.clone(), hash.clone());
        inputs.insert(path, hash);
    }
    let intermediate_strategy = cache["entries"]
        .as_array()
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry["name"] == "CMAKE_INTERMEDIATE_DIR_STRATEGY")
        })
        .and_then(|entry| entry["value"].as_str())
        .unwrap_or("")
        .to_owned();
    let cache_path = unit.build.join("CMakeCache.txt");
    recipe_inputs.insert(cache_path.clone(), file_fingerprint(&cache_path)?);
    Ok(Qualification {
        project_run: None,
        generator: index["cmake"]["generator"].clone(),
        toolchains: toolchains["toolchains"].clone(),
        inputs,
        guarded_inputs,
        recipe_inputs,
        intermediate_strategy,
    })
}

fn preset_inputs(unit: &CmakeUnit) -> Result<BTreeMap<PathBuf, String>> {
    let mut inputs = BTreeMap::new();
    if unit.settings.configure_preset.is_none() {
        return Ok(inputs);
    }
    let mut budget = 1024 * 1024;
    let mut bytes_left = 8 * 1024 * 1024;
    let mut pending = vec![
        unit.source.join("CMakePresets.json"),
        unit.source.join("CMakeUserPresets.json"),
    ];
    let mut visited = std::collections::BTreeSet::new();
    while let Some(path) = pending.pop() {
        if !path.exists() {
            inputs.insert(canonical_future(&path)?, "absent".into());
            continue;
        }
        let path = path.canonicalize()?;
        if !visited.insert(path.clone()) {
            continue;
        }
        ensure!(visited.len() <= 128, "Too many included preset files");
        record_input(&mut inputs, path.clone(), &mut budget)?;
        let bytes = read_bounded(&path, bytes_left)?;
        bytes_left = bytes_left.saturating_sub(bytes.len());
        let document: Value = serde_json::from_slice(&bytes)?;
        if let Some(includes) = document.get("include") {
            for include in includes
                .as_array()
                .context("Preset includes must be an array")?
            {
                let mut include = include
                    .as_str()
                    .context("Preset include must be a filename")?
                    .to_owned();
                for (key, value) in [
                    (
                        "fileDir",
                        path.parent().context("Preset parent")?.to_path_buf(),
                    ),
                    ("sourceDir", unit.source.clone()),
                    (
                        "sourceParentDir",
                        unit.source.parent().context("Source parent")?.to_path_buf(),
                    ),
                ] {
                    include = include.replace(&format!("${{{key}}}"), &display_path(&value));
                }
                for (key, value) in &unit.environment {
                    include = include.replace(&format!("$penv{{{key}}}"), value);
                }
                include = include.replace(
                    "${hostSystemName}",
                    if cfg!(windows) {
                        "Windows"
                    } else if cfg!(target_os = "macos") {
                        "Darwin"
                    } else {
                        "Linux"
                    },
                );
                include = include.replace("${pathListSep}", if cfg!(windows) { ";" } else { ":" });
                include = include.replace(
                    "${sourceDirName}",
                    &unit
                        .source
                        .file_name()
                        .context("Source directory name")?
                        .to_string_lossy(),
                );
                ensure!(
                    !include.contains('$'),
                    "Cannot track preset include macro in {include}; use a literal include path for this integration"
                );
                let included = path.parent().context("Preset parent")?.join(include);
                ensure!(
                    included.is_file(),
                    "Included preset file is unavailable: {}",
                    included.display()
                );
                pending.push(included);
            }
        }
    }
    Ok(inputs)
}

fn record_input(
    inputs: &mut BTreeMap<PathBuf, String>,
    path: PathBuf,
    budget: &mut usize,
) -> Result<()> {
    if inputs.contains_key(&path) {
        return Ok(());
    }
    ensure!(
        inputs.len() < 32768 && *budget > 0,
        "CMake input inventory exceeds its limit"
    );
    let storage_cost = path
        .to_string_lossy()
        .len()
        .saturating_mul(6)
        .saturating_add(80);
    ensure!(
        storage_cost <= *budget,
        "CMake input path inventory exceeds its storage limit"
    );
    *budget -= storage_cost;
    inputs.insert(path.clone(), input_fingerprint(&path)?);
    Ok(())
}
pub(crate) fn check_inputs(inputs: &BTreeMap<PathBuf, String>) -> Result<()> {
    for (path, expected) in inputs {
        if expected == "absent" {
            ensure!(!path.exists(), "Build input was added: {}", path.display());
            continue;
        }
        let actual = if expected.starts_with("directory:") {
            directory_fingerprint(path)?
        } else {
            input_fingerprint(path)?
        };
        ensure!(
            &actual == expected,
            "Build input changed: {}",
            path.display()
        );
    }
    Ok(())
}

fn directory_fingerprint(path: &Path) -> Result<String> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        ensure!(
            entries.len() < 32768,
            "Header search folder contains too many entries: {}",
            path.display()
        );
        let kind = entry.file_type()?;
        let link = if kind.is_symlink() {
            Some(fs::read_link(entry.path())?)
        } else {
            None
        };
        entries.insert(entry.file_name(), (kind.is_dir(), kind.is_file(), link));
    }
    let mut digest = Sha256::new();
    for (name, (directory, file, link)) in entries {
        digest.update(name.as_encoded_bytes());
        digest.update([0, directory as u8, file as u8]);
        if let Some(link) = link {
            digest.update(link.as_os_str().as_encoded_bytes());
        }
        digest.update([0]);
    }
    Ok(format!("directory:{:x}", digest.finalize()))
}

fn input_fingerprint(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let before = file.metadata()?;
    ensure!(before.is_file(), "Build input is not a regular file");
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    let mut total = 0;
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        ensure!(total <= before.len(), "Build input changed while hashing");
        digest.update(&buffer[..count]);
    }
    let after = file.metadata()?;
    ensure!(
        total == before.len() && before.modified()? == after.modified()?,
        "Build input changed while hashing"
    );
    Ok(format!("{:x}", digest.finalize()))
}
pub(crate) fn canonical_future(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return Ok(path.canonicalize()?);
    }
    let parent = path
        .parent()
        .context("Output path has no existing ancestor")?;
    Ok(canonical_future(parent)?.join(path.file_name().context("Invalid output path")?))
}

pub fn file_fingerprint(path: &Path) -> Result<String> {
    ensure!(
        fs::metadata(path)?.len() <= 1024 * 1024 * 1024,
        "Qualified file exceeds 1 GiB"
    );
    input_fingerprint(path)
}

pub fn fingerprint(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    ensure!(
        size > 0 && size <= 1024 * 1024 * 1024,
        "Image must be nonempty and at most 1 GiB"
    );
    let mut hash = Sha256::new();
    let mut bytes = [0; 65536];
    let mut total = 0;
    loop {
        let count = file.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        ensure!(total <= size, "Image changed while reading");
        hash.update(&bytes[..count]);
    }
    ensure!(total == size, "Image changed while reading");
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    regular_or_absent(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    no_follow(&mut options);
    let mut bytes = Vec::new();
    options
        .open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit,
        "{} exceeds the read limit",
        path.display()
    );
    Ok(bytes)
}

pub(crate) fn regular_or_absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file() && !metadata.file_type().is_symlink(),
                "Expected a regular file: {}",
                path.display()
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    metadata.file_attributes() & 0x400 == 0,
                    "Reparse-point build files are unsupported"
                );
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                #[cfg(target_os = "linux")]
                if metadata.nlink() == 2 {
                    use std::os::unix::fs::OpenOptionsExt;
                    let mut options = OpenOptions::new();
                    options.read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
                    if let Ok(file) = options.open(path)
                        && crate::storage::has_ntfs_short_name(&file, path, &metadata)
                    {
                        return Ok(());
                    }
                }
                ensure!(
                    metadata.nlink() == 1,
                    "Hard-linked build metadata is unsupported: {}",
                    path.display()
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub(crate) fn no_follow(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000);
    }
}

pub(crate) fn write_owned(path: &Path, bytes: &[u8]) -> Result<()> {
    regular_or_absent(path)?;
    let directory = path.parent().context("Build metadata parent")?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        regular_or_absent(path)?;
        match file.persist(path) {
            Ok(_) => break,
            Err(error)
                if cfg!(windows)
                    && matches!(error.error.raw_os_error(), Some(5 | 32 | 33))
                    && std::time::Instant::now() < deadline =>
            {
                file = error.file;
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error.error.into()),
        }
    }
    Ok(())
}

pub(crate) fn safe_directory(root: &Path, path: &Path) -> Result<()> {
    let relative = path
        .strip_prefix(root)
        .context("Build metadata outside root")?;
    let root = root.canonicalize()?;
    let mut current = root.clone();
    for component in relative.components() {
        ensure!(
            matches!(component, std::path::Component::Normal(_)),
            "Invalid metadata directory"
        );
        current.push(component);
        if current.exists() {
            ensure!(
                current.canonicalize()?.starts_with(&root),
                "Build metadata directory escaped selected build root"
            );
        } else {
            fs::create_dir(&current)?;
        }
    }
    ensure!(
        path.canonicalize()?.starts_with(root),
        "Build metadata directory escaped selected build root"
    );
    Ok(())
}

pub(crate) fn is_owned_output_directory(path: &Path) -> bool {
    [
        ".bkpt-build.json",
        ".bkpt-external.json",
        ".bkpt-recipe.json",
    ]
    .iter()
    .any(|name| path.join(name).is_file())
}

pub(crate) fn validate_output_directory(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "Choose an absolute build output folder");
    let path = canonical_future(path)?;
    if !path.exists() || is_owned_output_directory(&path) {
        return Ok(());
    }
    for entry in fs::read_dir(&path)? {
        let entry = entry?.path();
        if entry == path.join(".bkpt-build.lock") {
            regular_or_absent(&entry)?;
            continue;
        }
        if entry == path.join("bkpt-recipe") && is_owned_output_directory(&entry) {
            continue;
        }
        anyhow::bail!(
            "Build output folder {} contains project files or unowned outputs; choose an empty or BKPT-owned folder",
            path.display()
        );
    }
    Ok(())
}

pub(crate) fn display_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    #[cfg(windows)]
    let path = path.strip_prefix("\\\\?\\").unwrap_or(&path);
    path.replace('\\', "/")
}

fn nonce() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}
