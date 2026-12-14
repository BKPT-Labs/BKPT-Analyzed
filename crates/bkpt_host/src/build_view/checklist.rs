// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

#[derive(Clone, serde::Serialize)]
pub(super) struct Requirement {
    pub stage: Stage,
    pub unit: Option<String>,
    pub field: String,
    pub label: String,
    pub detail: String,
    pub complete: bool,
}

pub(super) fn requirements(
    project: &BuildProject,
    configuration: &str,
    issues: &[native::Issue],
    languages: &BTreeMap<String, native::Languages>,
    tools_checked: bool,
    built: bool,
) -> Vec<Requirement> {
    let mut result = Vec::new();
    let mut covered = std::collections::BTreeSet::new();
    let mut add = |stage,
                   unit: Option<&BuildUnit>,
                   field: &str,
                   label: &str,
                   passed: &str,
                   fields: &[&str]| {
        let problems: Vec<_> = issues
            .iter()
            .enumerate()
            .filter(|(_, issue)| {
                issue.stage == stage
                    && issue.unit.as_deref() == unit.map(|unit| unit.id.as_str())
                    && fields.contains(&issue.field.as_str())
            })
            .collect();
        covered.extend(problems.iter().map(|(index, _)| *index));
        result.push(Requirement {
            stage,
            unit: unit.map(|unit| unit.id.clone()),
            field: field.into(),
            label: unit.map_or_else(|| label.into(), |unit| format!("{} · {label}", unit.label)),
            detail: if problems.is_empty() {
                passed.into()
            } else {
                problems
                    .iter()
                    .map(|(_, issue)| issue.message.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            },
            complete: problems.is_empty(),
        });
    };
    add(
        Stage::Cores,
        None,
        "cores",
        "Names, cores & images",
        "The project, cores and firmware images have names and architectures.",
        &["cores"],
    );
    if let Some(configuration) = project
        .configurations
        .iter()
        .find(|item| item.id == configuration)
    {
        for unit in &configuration.units {
            let native = unit.provider.id == "native-cmake";
            add(
                Stage::Sources,
                Some(unit),
                "sources",
                if native {
                    "Source files"
                } else {
                    "Build recipe"
                },
                if native {
                    "At least one source is selected and the selected paths exist."
                } else {
                    "The source folder and build recipe are available. Check build tools will verify its preset and toolchain."
                },
                &["sources", "source", "settings"],
            );
            if native {
                add(
                    Stage::Includes,
                    Some(unit),
                    "includeDirectories",
                    "Header paths (optional)",
                    "Any selected header paths are valid. Building verifies that all required headers can be found.",
                    &["includeDirectories"],
                );
                for (field, label, passed) in [
                    (
                        "profile",
                        "CPU / compiler profile",
                        "A compiler profile is selected for this application.",
                    ),
                    (
                        "linkerScript",
                        "Linker script",
                        "Any selected script exists. When left empty, the toolchain or linker flags must provide the memory layout.",
                    ),
                    (
                        "compileArguments",
                        "Compiler options",
                        "Required CPU compiler options are present.",
                    ),
                    (
                        "linkArguments",
                        "Linker options",
                        "Required CPU linker options are present.",
                    ),
                ] {
                    add(
                        Stage::BuildSettings,
                        Some(unit),
                        field,
                        label,
                        passed,
                        &[field],
                    );
                }
            }
            let needed = languages.get(&unit.id).copied().unwrap_or_default();
            let cmake = if native {
                bkpt_build::native_cmake::Settings::from_provider(&unit.provider)
                    .ok()
                    .map(|settings| settings.cmake)
            } else {
                CmakeSettings::from_provider(&unit.provider).ok()
            };
            let cube = unit.tool_source.is_some();
            for (role, label, required) in [
                ("cmake", "CMake", cmake.is_some() && !cube),
                (
                    "ninja",
                    "Ninja",
                    !cube
                        && cmake.as_ref().is_some_and(|settings| {
                            settings
                                .generator
                                .as_deref()
                                .is_some_and(|generator| generator.starts_with("Ninja"))
                        }),
                ),
                (
                    "compiler_c",
                    "C / assembly compiler",
                    native && !cube && (needed.c || needed.assembly),
                ),
                ("compiler_cxx", "C++ compiler", native && !cube && needed.cxx),
                ("cube", "STM32CubeCLI", cube),
                (
                    "builder",
                    "Build executable",
                    unit.provider.id == "external-build",
                ),
            ] {
                if role == "cube" && !cube { continue; }
                let scoped = format!("{}/{}/{role}", configuration.id, unit.id);
                if required
                    || issues.iter().any(|issue| {
                        issue.stage == Stage::Tools
                            && issue.unit.as_deref() == Some(&unit.id)
                            && (issue.field == scoped || issue.field == role)
                    })
                {
                    let fields = if role == "compiler_c" {
                        vec![role, scoped.as_str(), "compiler"]
                    } else {
                        vec![role, scoped.as_str()]
                    };
                    add(
                        Stage::Tools,
                        Some(unit),
                        role,
                        label,
                        "An executable is available for this application. Building verifies it can compile the project.",
                        &fields,
                    );
                }
            }
            if native && !cube && !needed.c && !needed.cxx && !needed.assembly {
                add(
                    Stage::Tools,
                    Some(unit),
                    "compiler_c",
                    "Compiler selection",
                    "A compiler is available. Selecting sources determines which compiler languages are required.",
                    &["compiler"],
                );
            }
            add(
                Stage::Tools,
                Some(unit),
                "output",
                "Output folder",
                "An absolute output folder is selected for this application.",
                &["output"],
            );
        }
        // Successful operations are evidence, never prerequisites for running Build.
        if tools_checked && configuration.units.iter().any(|unit| unit.provider.id == "cmake")
        {
            add(
                Stage::Tools,
                None,
                "verify",
                "Compiler & toolchain verified",
                "CMake successfully configured this project with these tools, presets and output folders.",
                &["verify"],
            );
        }
    }
    add(
        Stage::Build,
        None,
        "images",
        "Firmware targets",
        "Firmware targets are assigned to the configured images.",
        &["images"],
    );
    if built {
        add(
            Stage::Build,
            None,
            "build",
            "Successful build",
            "Current firmware outputs were built successfully.",
            &["build"],
        );
    }
    for (_, issue) in issues
        .iter()
        .enumerate()
        .filter(|(index, _)| !covered.contains(index))
    {
        result.push(Requirement {
            stage: issue.stage,
            unit: issue.unit.clone(),
            field: issue.field.clone(),
            label: match issue.field.as_str() {
                "configuration" => "Build configuration",
                "output" => "Output folders",
                "settings" => "Build settings",
                "generator" => "Build engine",
                _ => "Setting needs attention",
            }
            .into(),
            detail: issue.message.clone(),
            complete: false,
        });
    }
    result
}
