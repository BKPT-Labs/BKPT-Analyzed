// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use bkpt_build::resources::Membership;

pub(super) static PROFILES: std::sync::LazyLock<Result<serde_json::Value>> =
    std::sync::LazyLock::new(|| {
        Ok(serde_json::from_str(include_str!(
            "compiler_profiles.json"
        ))?)
    });

#[derive(Default)]
pub(super) struct Validation {
    pub checked_tools: Option<super::readiness::CheckedTools>,
    pub recipe_epoch: u64,
    pub issues: Vec<Issue>,
    pub requirements: Vec<super::checklist::Requirement>,
    pub checking: Option<Task<()>>,
    pub revision: u64,
    pub invalid: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub(super) struct Issue {
    pub stage: Stage,
    pub unit: Option<String>,
    pub field: String,
    pub message: String,
}

#[derive(Clone, Copy, Default, serde::Serialize)]
pub(super) struct Languages {
    pub c: bool,
    pub cxx: bool,
    pub assembly: bool,
}

impl BuildView {
    pub(super) fn refresh_readiness(&mut self, cx: &mut Context<Self>) {
        self.validation.revision += 1;
        if !self.owner_available(cx) {
            self.validation.issues.clear();
            self.validation.requirements.clear();
            self.validation.checking = None;
            self.validation.invalid = Some("Add the project folder back to the workspace.".into());
            return;
        }
        let revision = self.validation.revision;
        let (project, local) = match self.edited(cx) {
            Ok(edited) => edited,
            Err(error) => {
                self.validation.issues.clear();
                self.validation.requirements.clear();
                self.validation.checking = None;
                self.validation.invalid = Some(format!("Correct the invalid setting: {error:#}"));
                return;
            }
        };
        let Some(root) = self.root.clone() else {
            return;
        };
        let configuration = self.configuration.clone();
        let tools_checked = self
            .validation
            .checked_tools
            .as_ref()
            .is_some_and(|checked| {
                checked.matches(
                    &project,
                    &local,
                    &configuration,
                    self.validation.recipe_epoch,
                )
            });
        let built = !self.outputs_stale
            && self.outcomes.as_ref().is_some_and(|outcome| {
                outcome.failure.is_none()
                    && project
                        .configurations
                        .iter()
                        .find(|item| item.id == configuration)
                        .is_some_and(|config| {
                            !config.images.is_empty()
                                && config.images.iter().all(|binding| {
                                    outcome.units.get(&binding.unit).is_some_and(|unit| {
                                        unit.artifacts.contains_key(&binding.artifact)
                                    })
                                })
                        })
            });
        self.validation.checking = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let (issues, requirements) = cx
                .background_spawn(async move {
                    let (issues, languages) =
                        inspect_settings(&project, &local, &root, &configuration, tools_checked);
                    let requirements = super::checklist::requirements(
                        &project,
                        &configuration,
                        &issues,
                        &languages,
                        tools_checked,
                        built,
                    );
                    (issues, requirements)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.validation.revision == revision {
                    this.validation.invalid = None;
                    this.validation.checking = None;
                    this.validation.issues = issues;
                    this.validation.requirements = requirements;

                    cx.notify();
                }
            })
            .log_err();
        }));
    }
}
fn inspect_settings(
    project: &BuildProject,
    local: &LocalBindings,
    root: &Path,
    configuration_id: &str,
    tools_checked: bool,
) -> (Vec<Issue>, BTreeMap<String, Languages>) {
    let effective = service::effective_tools(project, local);
    let local = &effective;
    let mut issues = Vec::new();
    let mut languages = BTreeMap::new();
    let mut issue = |stage, unit: Option<&str>, field: &str, message: String| {
        issues.push(Issue {
            stage,
            unit: unit.map(str::to_owned),
            field: field.into(),
            message,
        });
    };
    if project.label.trim().is_empty()
        || project.processors.is_empty()
        || project.processors.iter().any(|core| {
            core.label.trim().is_empty()
                || core.architecture.is_empty()
                || !project
                    .images
                    .iter()
                    .any(|image| image.key.core_role == core.id)
                || project
                    .images
                    .iter()
                    .filter(|image| image.key.core_role == core.id)
                    .any(|image| image.label.trim().is_empty())
        })
    {
        issue(
            Stage::Cores,
            None,
            "cores",
            "Name the project, each core and its firmware images, and choose an architecture."
                .into(),
        );
    }
    let Some(configuration) = project
        .configurations
        .iter()
        .find(|item| item.id == configuration_id)
    else {
        for stage in [
            Stage::Cores,
            Stage::Sources,
            Stage::Includes,
            Stage::BuildSettings,
            Stage::Tools,
        ] {
            issue(
                stage,
                None,
                "configuration",
                "Choose a build configuration.".into(),
            );
        }
        return (issues, languages);
    };
    if configuration.units.is_empty() {
        for stage in [
            Stage::Sources,
            Stage::Includes,
            Stage::BuildSettings,
            Stage::Tools,
        ] {
            issue(
                stage,
                None,
                "configuration",
                "Add an application first.".into(),
            );
        }
    }
    if configuration.images.is_empty() {
        issue(
            Stage::Build,
            None,
            "images",
            if tools_checked {
                "Choose a firmware target below before building for debug."
            } else {
                "Configure to discover firmware targets."
            }
            .into(),
        );
    }
    let outputs: Vec<_> = local
        .build_directories
        .values()
        .flat_map(|units| units.values().map(PathBuf::from))
        .collect();
    for unit in &configuration.units {
        let mut add = |stage, field: &str, message: String| {
            issue(
                stage,
                Some(&unit.id),
                field,
                format!("{}: {message}", unit.label),
            )
        };
        if !local
            .build_directories
            .get(&configuration.id)
            .and_then(|directories| directories.get(&unit.id))
            .is_some_and(|path| Path::new(path).is_absolute())
        {
            add(
                Stage::Tools,
                "output",
                "Choose an absolute build output folder.".into(),
            );
        }
        if unit.provider.id != "native-cmake" {
            for entry in super::readiness::inspect_imported(unit, local, root, &configuration.id) {
                issue(
                    entry.stage,
                    entry.unit.as_deref(),
                    &entry.field,
                    entry.message,
                );
            }
            continue;
        }
        let core = project.processors.iter().find(|core| {
            unit.extra
                .get("bkptImage")
                .is_some_and(|image| image["coreRole"] == core.id)
        });
        let profile = unit
            .extra
            .get("bkptCompilerProfile")
            .and_then(|value| value.as_str());
        if let Some(core) = core {
            if !profile.is_some_and(|label| {
                label == "Custom flags"
                    || PROFILES.as_ref().is_ok_and(|profiles| {
                        profiles["profiles"].as_array().is_some_and(|profiles| {
                            profiles.iter().any(|profile| {
                                profile["label"] == label
                                    && profile["architecture"] == core.architecture
                            })
                        })
                    })
            }) {
                add(
                    Stage::BuildSettings,
                    "profile",
                    "Choose a CPU / compiler profile, or Custom flags.".into(),
                );
            }
        } else if unit.extra.contains_key("bkptImage") {
            add(
                Stage::Cores,
                "cores",
                "Choose a core for this application.".into(),
            );
        }
        let mut settings =
            match bkpt_build::includes::settings(project, &configuration.id, &unit.id) {
                Ok(settings) => settings,
                Err(error) => {
                    add(Stage::BuildSettings, "settings", format!("{error:#}"));
                    continue;
                }
            };
        if let Err(error) = bkpt_build::includes::bind(&mut settings, project, local) {
            add(Stage::Includes, "includeDirectories", format!("{error:#}"));
        }
        let ninja = settings
            .cmake
            .generator
            .as_deref()
            .is_some_and(|generator| generator.starts_with("Ninja"));
        if !settings.include_bindings.is_empty() && !ninja {
            add(
                Stage::Tools,
                "generator",
                "Choose Ninja to track external header dependencies.".into(),
            );
        }
        let source = root.join(&unit.source_root);
        let mut needed = Languages::default();
        for target in &settings.targets {
            if core.is_some_and(|core| core.architecture != "x86")
                && profile == Some("Custom flags")
            {
                for (field, flags, label) in [
                    ("compileArguments", &target.compile_options, "compiler"),
                    ("linkArguments", &target.link_options, "linker"),
                ] {
                    if !flags.iter().flatten().any(|flag| !flag.trim().is_empty()) {
                        add(
                            Stage::BuildSettings,
                            field,
                            format!(
                                "Enter custom CPU {label} flags, or choose a supplied CPU profile."
                            ),
                        );
                    }
                }
            }
            match target.sources.inspect(&source, &outputs) {
                Err(error) => add(Stage::Sources, "sources", format!("{error:#}")),
                Ok(inventory) => {
                    if !inventory.missing_files.is_empty() || !inventory.missing_folders.is_empty()
                    {
                        add(
                            Stage::Sources,
                            "sources",
                            "A selected source file or folder is missing.".into(),
                        );
                    }
                    let mut compiled = false;
                    for resource in inventory
                        .resources
                        .values()
                        .filter(|resource| resource.membership == Membership::Compiled)
                    {
                        compiled = true;
                        match resource.language {
                            Some("C") => needed.c = true,
                            Some("CXX") => needed.cxx = true,
                            Some("ASM") => needed.assembly = true,
                            _ => {}
                        }
                    }
                    if !compiled {
                        add(
                            Stage::Sources,
                            "sources",
                            "Select at least one source file or folder to build.".into(),
                        );
                    }
                }
            }
            if let Some(script) = &target.linker_script
                && !source.join(script).is_file()
            {
                add(
                    Stage::BuildSettings,
                    "linkerScript",
                    format!("Linker script {script} does not exist."),
                );
            }
            for include in &target.include_directories {
                if let Err(error) = include.resolve(&source, &settings.include_bindings) {
                    add(Stage::Includes, "includeDirectories", format!("{error:#}"));
                }
            }
        }
        if let Some(provider) = &unit.tool_source {
            if let Err(error) = bkpt_build::cubecli::check_context(root, provider) {
                add(Stage::Tools, "cube", format!("{error:#}"));
            } else if service::tool(local, &configuration.id, &unit.id, "cube").is_err() {
                add(
                    Stage::Tools,
                    "cube",
                    "Choose an installed STM32CubeCLI in Tools.".into(),
                );
            }
            languages.insert(unit.id.clone(), needed);
            continue;
        }
        for (id, label, required) in [
            ("cmake", "CMake", true),
            ("ninja", "Ninja", ninja),
            (
                "compiler_c",
                "C / assembly compiler",
                needed.c || needed.assembly,
            ),
            ("compiler_cxx", "C++ compiler", needed.cxx),
        ] {
            if !required {
                continue;
            }
            let scoped_key = format!("{}/{}/{id}", configuration.id, unit.id);
            let field = if id.starts_with("compiler_") || local.tools.contains_key(&scoped_key) {
                scoped_key.as_str()
            } else {
                id
            };
            match service::tool(local, &configuration.id, &unit.id, id) {
                Err(_) => add(Stage::Tools, field, format!("Choose an installed {label}.")),
                Ok(path) => {
                    if id.starts_with("compiler_")
                        && let Some(core) = core
                        && let Some((architecture, _)) = native_controls::compiler_family(&path)
                        && architecture != core.architecture
                    {
                        add(
                            Stage::Tools,
                            field,
                            format!(
                                "The selected {label} targets {architecture}; select a compiler for {}.",
                                core.architecture
                            ),
                        );
                    }
                }
            }
        }
        if !needed.c
            && !needed.cxx
            && !needed.assembly
            && service::tool(local, &configuration.id, &unit.id, "compiler_c").is_err()
            && service::tool(local, &configuration.id, &unit.id, "compiler_cxx").is_err()
        {
            add(Stage::Tools, "compiler", "Choose at least one compiler. Selecting sources determines which compiler is required.".into());
        }
        languages.insert(unit.id.clone(), needed);
    }
    if let Err(error) = service::validate_output_bindings(project, local) {
        issue(Stage::Tools, None, "output", format!("{error:#}"));
    }
    (issues, languages)
}

#[cfg(test)]
mod reopen_tests {
    use super::{Stage, inspect_settings, new_local, service};
    use anyhow::Result;

    #[test]
    fn saved_build_mapping_needs_no_in_memory_history() -> Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("CMakeLists.txt"), "project(example)")?;
        let mut project = service::new_cmake_project("Firmware", "arm")?;
        let config = &mut project.configurations[0];
        let unit = config.units[0].id.clone();
        config.images.push(bkpt_build::ImageBinding {
            image: project.images[0].key.clone(),
            unit: unit.clone(),
            artifact: "example".into(),
            extra: Default::default(),
        });
        let configuration = config.id.clone();
        let mut local = new_local(&project);
        local
            .build_directories
            .entry(configuration.clone())
            .or_default()
            .insert(unit, root.path().join("out").display().to_string());
        for role in ["cmake", "ninja"] {
            local
                .tools
                .insert(role.into(), std::env::current_exe()?.display().to_string());
        }
        let (issues, languages) =
            inspect_settings(&project, &local, root.path(), &configuration, false);
        assert!(
            issues
                .iter()
                .all(|issue| !matches!(issue.stage, Stage::Tools | Stage::Build)),
            "{issues:?}"
        );
        let rows = super::super::checklist::requirements(
            &project,
            &configuration,
            &issues,
            &languages,
            false,
            false,
        );
        assert!(rows.iter().any(|row| row.field == "images" && row.complete));
        assert!(
            rows.iter()
                .all(|row| !matches!(row.field.as_str(), "verify" | "build"))
        );
        local.tools.remove("cmake");
        let (issues, _) = inspect_settings(&project, &local, root.path(), &configuration, false);
        assert!(
            issues
                .iter()
                .any(|issue| issue.stage == Stage::Tools && issue.field.ends_with("cmake"))
        );
        Ok(())
    }
}
