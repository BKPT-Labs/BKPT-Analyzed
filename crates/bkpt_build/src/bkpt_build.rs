// SPDX-License-Identifier: GPL-3.0-or-later

pub mod cmake;
pub mod cmake_driver;
pub mod compile_context;
pub mod cubecli;
pub mod execution;
pub mod external;
pub mod generator;
pub mod handoff;
pub mod hooks;
pub mod imports;
pub mod includes;
pub mod launch_cache;
pub mod native_cmake;
pub mod receipt;
pub mod reconcile;
pub mod resources;
pub mod service;
pub mod settings;
pub mod stage;
pub mod storage;

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub type Extra = Map<String, Value>;
pub const PROJECT_SCHEMA_VERSION: u32 = 4;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildProject {
    pub schema_version: u32,
    pub id: String,
    pub label: String,
    pub processors: Vec<Processor>,
    pub images: Vec<Image>,
    pub configurations: Vec<Configuration>,
    #[serde(default, skip_serializing_if = "includes::ProjectIncludes::is_empty")]
    pub include_settings: includes::ProjectIncludes,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Processor {
    pub id: String,
    pub label: String,
    /// Catalog/provider identity. Mixed projects have one architecture per processor.
    pub architecture: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageKey {
    pub core_role: String,
    pub image_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Image {
    pub key: ImageKey,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_domain: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Configuration {
    pub id: String,
    pub label: String,
    pub units: Vec<BuildUnit>,
    pub images: Vec<ImageBinding>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildUnit {
    pub id: String,
    pub label: String,
    pub source_root: String,
    pub provider: Provider,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<hooks::Hook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_source: Option<Provider>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    pub id: String,
    pub schema_version: u32,
    pub settings: Map<String, Value>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageBinding {
    pub image: ImageKey,
    pub unit: String,
    /// Provider-owned artifact selector, never a filename search or a built-file claim.
    pub artifact: String,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug)]
pub struct BuildPlan<'a> {
    pub configuration: &'a Configuration,
    pub images: Vec<&'a ImageBinding>,
    /// Dependency levels only; shared build directories may still require serialization.
    pub stages: Vec<Vec<&'a BuildUnit>>,
}

impl BuildProject {
    pub fn validate(&self) -> Result<()> {
        includes::validate(self)?;
        ensure!(
            (1..=PROJECT_SCHEMA_VERSION).contains(&self.schema_version),
            "Unsupported build project schema version {}; expected {PROJECT_SCHEMA_VERSION}",
            self.schema_version
        );
        text(&self.id, "Project ID")?;
        text(&self.label, "Project label")?;
        count(self.processors.len(), 32, "processors")?;
        count(self.images.len(), 512, "images")?;
        count(self.configurations.len(), 256, "configurations")?;
        let mut processors = BTreeSet::new();
        for processor in &self.processors {
            text(&processor.id, "Processor ID")?;
            text(&processor.label, "Processor label")?;
            text(&processor.architecture, "Processor architecture")?;
            if let Some(device) = &processor.device {
                text(device, "Device")?;
            }
            ensure!(
                processors.insert(&processor.id),
                "Duplicate processor ID {}",
                processor.id
            );
        }
        let mut images = BTreeSet::new();
        for image in &self.images {
            text(&image.key.image_id, "Image ID")?;
            text(&image.label, "Image label")?;
            ensure!(
                processors.contains(&image.key.core_role),
                "Image {} references unknown processor {}",
                image.key.image_id,
                image.key.core_role
            );
            ensure!(images.insert(&image.key), "Duplicate image {:?}", image.key);
            if let Some(domain) = &image.security_domain {
                text(domain, "Security domain")?;
            }
        }
        let mut configurations = BTreeSet::new();
        for configuration in &self.configurations {
            text(&configuration.id, "Configuration ID")?;
            text(&configuration.label, "Configuration label")?;
            ensure!(
                configurations.insert(&configuration.id),
                "Duplicate configuration ID {}",
                configuration.id
            );
            count(configuration.units.len(), 512, "build units")?;
            ensure!(configuration.images.len() <= 512, "Too many image bindings");
            let mut units = BTreeSet::new();
            for unit in &configuration.units {
                text(&unit.id, "Build unit ID")?;
                text(&unit.label, "Build unit label")?;
                portable_path(&unit.source_root)?;
                if let Some(source) = &unit.tool_source {
                    ensure!(
                        self.schema_version >= 3,
                        "Tool sources require project schema version 3"
                    );
                    text(&source.id, "Tool source ID")?;
                    ensure!(
                        source.schema_version > 0,
                        "Tool source requires a schema version"
                    );
                    if source.id == "stm32cube" {
                        cubecli::Settings::from_provider(source)?;
                    }
                }
                text(&unit.provider.id, "Build provider ID")?;
                ensure!(
                    unit.provider.schema_version > 0,
                    "Provider {} requires a schema version",
                    unit.provider.id
                );
                ensure!(
                    units.insert(&unit.id),
                    "Duplicate build unit {} in {}",
                    unit.id,
                    configuration.id
                );
                ensure!(unit.depends_on.len() <= 512, "Too many build dependencies");
                ensure!(
                    unit.hooks.len() <= 64,
                    "Choose at most 64 hooks per build unit"
                );
                ensure!(
                    self.schema_version >= 2 || unit.hooks.is_empty(),
                    "Build hooks require project schema version 2"
                );
                let mut hook_ids = BTreeSet::new();
                let mut replacements = BTreeSet::new();
                for hook in &unit.hooks {
                    hook.validate()?;
                    ensure!(hook_ids.insert(&hook.id), "Duplicate hook ID {}", hook.id);
                    if let Some(image) = &hook.image {
                        ensure!(
                            configuration
                                .images
                                .iter()
                                .any(|binding| &binding.image == image && binding.unit == unit.id),
                            "Hook image must be mapped to its build unit"
                        );
                        if hook.replaces_image.is_some() {
                            ensure!(
                                replacements.insert(image),
                                "Only one hook may replace an image"
                            );
                        }
                    }
                }
            }
            for unit in &configuration.units {
                let mut dependencies = BTreeSet::new();
                for dependency in &unit.depends_on {
                    ensure!(
                        units.contains(dependency),
                        "Build unit {} references unknown dependency {dependency}",
                        unit.id
                    );
                    ensure!(
                        dependencies.insert(dependency),
                        "Duplicate dependency {dependency} for {}",
                        unit.id
                    );
                }
            }
            let mut bindings = BTreeSet::new();
            let mut artifacts = BTreeSet::new();
            for binding in &configuration.images {
                ensure!(
                    images.contains(&binding.image),
                    "Unknown image binding {:?} in {}",
                    binding.image,
                    configuration.id
                );
                ensure!(
                    bindings.insert(&binding.image),
                    "Duplicate image binding {:?}",
                    binding.image
                );
                ensure!(
                    units.contains(&binding.unit),
                    "Image references unknown build unit {}",
                    binding.unit
                );
                text(&binding.artifact, "Artifact selector")?;
                ensure!(
                    artifacts.insert((&binding.unit, &binding.artifact)),
                    "Multiple images select the same artifact in unit {}; explicit artifact sharing is not supported",
                    binding.unit
                );
            }
            dependency_stages(configuration)?;
        }
        Ok(())
    }

    /// Planning is passive. Provider qualification, workspace trust and tool resolution
    /// are still required before any execution, including for recognized provider IDs.
    pub fn plan(&self, configuration_id: &str) -> Result<BuildPlan<'_>> {
        self.validate()?;
        let configuration = self
            .configurations
            .iter()
            .find(|item| item.id == configuration_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown configuration {configuration_id}"))?;
        Ok(BuildPlan {
            configuration,
            images: configuration.images.iter().collect(),
            stages: dependency_stages(configuration)?,
        })
    }

    pub fn plan_images(
        &self,
        configuration_id: &str,
        requested: &[ImageKey],
    ) -> Result<BuildPlan<'_>> {
        ensure!(!requested.is_empty(), "Select at least one image");
        let mut plan = self.plan(configuration_id)?;
        let selected: BTreeSet<_> = requested.iter().collect();
        ensure!(
            selected.len() == requested.len(),
            "Duplicate requested image"
        );
        plan.images
            .retain(|binding| selected.contains(&binding.image));
        ensure!(
            plan.images.len() == selected.len(),
            "Requested image is not bound in configuration {configuration_id}"
        );
        let units: BTreeMap<_, _> = plan
            .configuration
            .units
            .iter()
            .map(|unit| (unit.id.as_str(), unit))
            .collect();
        let mut pending: Vec<_> = plan
            .images
            .iter()
            .map(|binding| binding.unit.as_str())
            .collect();
        let mut required = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if required.insert(id) {
                let unit = units
                    .get(id)
                    .ok_or_else(|| anyhow::anyhow!("Unknown build unit {id}"))?;
                pending.extend(unit.depends_on.iter().map(String::as_str));
            }
        }
        for stage in &mut plan.stages {
            stage.retain(|unit| required.contains(unit.id.as_str()));
        }
        plan.stages.retain(|stage| !stage.is_empty());
        Ok(plan)
    }
}

fn dependency_stages(configuration: &Configuration) -> Result<Vec<Vec<&BuildUnit>>> {
    let mut completed = BTreeSet::new();
    let mut stages = Vec::new();
    while completed.len() < configuration.units.len() {
        let ready: Vec<_> = configuration
            .units
            .iter()
            .filter(|unit| {
                !completed.contains(&unit.id)
                    && unit
                        .depends_on
                        .iter()
                        .all(|dependency| completed.contains(dependency))
            })
            .collect();
        if ready.is_empty() {
            let blocked: Vec<_> = configuration
                .units
                .iter()
                .filter(|unit| !completed.contains(&unit.id))
                .map(|unit| unit.id.as_str())
                .collect();
            bail!(
                "Build dependency cycle in {}: {}",
                configuration.id,
                blocked.join(", ")
            );
        }
        completed.extend(ready.iter().map(|unit| &unit.id));
        stages.push(ready);
    }
    Ok(stages)
}

pub(crate) fn text(value: &str, field: &str) -> Result<()> {
    ensure!(
        !value.trim().is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control),
        "{field} must be nonempty text without control characters (up to 4096 bytes)"
    );
    Ok(())
}

fn count(value: usize, maximum: usize, field: &str) -> Result<()> {
    ensure!(
        (1..=maximum).contains(&value),
        "Expected 1..{maximum} {field}"
    );
    Ok(())
}

pub(crate) fn portable_path(value: &str) -> Result<()> {
    text(value, "Project-relative path")?;
    ensure!(
        !value.starts_with(['/', '\\'])
            && !value.contains([':', '\\'])
            && !value.split('/').any(|part| part == ".."),
        "Use a project-relative path with forward slashes: {value}"
    );
    Ok(())
}

pub const LOCAL_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostOs {
    Win,
    Linux,
    Mac,
}

impl HostOs {
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Win
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Linux
        }
    }

}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalBindings {
    pub schema_version: u32,
    pub project_id: String,
    #[serde(default)]
    pub tools: BTreeMap<String, String>,
    /// Configuration ID → build unit ID → host-local directory.
    #[serde(default)]
    pub build_directories: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub include_roots: BTreeMap<String, includes::Binding>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl LocalBindings {
    pub fn validate_for(&self, project: &BuildProject) -> Result<()> {
        self.validate_paths_for(project, HostOs::current())
    }

    pub fn validate_paths_for(&self, project: &BuildProject, os: HostOs) -> Result<()> {
        project.validate()?;
        ensure!(
            self.schema_version == LOCAL_SCHEMA_VERSION,
            "Unsupported build local schema version {}",
            self.schema_version
        );
        ensure!(
            self.project_id == project.id,
            "Local bindings belong to a different project"
        );
        for (tool, path) in &self.tools {
            text(tool, "Tool ID")?;
            Self::absolute_path(os, path)?;
        }
        for (id, binding) in &self.include_roots {
            if project.include_settings.roots.contains_key(id) { Self::absolute_path(os, &binding.path)?; }
        }
        for (configuration_id, bindings) in &self.build_directories {
            let configuration = project
                .configurations
                .iter()
                .find(|item| &item.id == configuration_id)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Local directory references unknown configuration {configuration_id}"
                    )
                })?;
            for (unit_id, path) in bindings {
                ensure!(
                    configuration.units.iter().any(|unit| &unit.id == unit_id),
                    "Local directory references unknown unit {unit_id}"
                );
                Self::absolute_path(os, path)?;
            }
        }
        Ok(())
    }

    fn absolute_path(os: HostOs, path: &str) -> Result<()> {
        text(path, "Local path")?;
        let absolute = match os {
            HostOs::Win => {
                ensure!(
                    !path.starts_with("\\\\?\\") || !path.contains('/'),
                    "Verbatim Windows paths require backslashes"
                );
                let path = path.strip_prefix("\\\\?\\").unwrap_or(path);
                let bytes = path.as_bytes();
                bytes.first().is_some_and(u8::is_ascii_alphabetic)
                    && bytes.get(1) == Some(&b':')
                    && bytes
                        .get(2)
                        .is_some_and(|value| *value == b'/' || *value == b'\\')
            }
            HostOs::Linux | HostOs::Mac => path.starts_with('/'),
        };
        ensure!(
            absolute,
            "Use an absolute local {:?} path: {path}; network execution is not yet supported",
            os
        );
        Ok(())
    }
}
