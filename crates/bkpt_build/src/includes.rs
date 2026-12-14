// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{BuildProject, LocalBindings, native_cmake};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub fn group_id(image: &crate::ImageKey) -> String {
    format!(
        "image:{}:{}{}",
        image.core_role.len(),
        image.core_role,
        image.image_id
    )
}

pub fn parse_depfile(text: &str) -> Result<Vec<String>> {
    let text = text.replace("\\\r\n", "").replace("\\\n", "");
    let rule = text
        .lines()
        .next()
        .context("Empty compiler dependency file")?;
    let split = rule
        .char_indices()
        .find(|(index, character)| {
            *character == ':'
                && rule[..*index]
                    .chars()
                    .rev()
                    .take_while(|character| *character == '\\')
                    .count()
                    % 2
                    == 0
                && rule
                    .get(index + 1..)
                    .is_some_and(|tail| tail.starts_with(char::is_whitespace))
        })
        .map(|(index, _)| index)
        .context("Invalid compiler dependency rule")?;
    let mut characters = rule[split + 1..].chars().peekable();
    let mut word = String::new();
    let mut paths = Vec::new();
    while let Some(character) = characters.next() {
        if character == '\\'
            && characters
                .peek()
                .is_some_and(|next| next.is_whitespace() || ['#', ':', '\\'].contains(next))
        {
            if let Some(next) = characters.next() {
                word.push(next);
            }
        } else if character == '$' && characters.peek() == Some(&'$') {
            characters.next();
            word.push('$');
        } else if character.is_whitespace() {
            if !word.is_empty() {
                paths.push(std::mem::take(&mut word));
            }
        } else {
            word.push(character);
        }
    }
    if !word.is_empty() {
        paths.push(word);
    }
    ensure!(
        !paths.is_empty() && paths.len() <= 32768,
        "Compiler dependency inventory is empty or too large"
    );
    Ok(paths)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Directory {
    Relative(String),
    Qualified {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        system: bool,
    },
}

impl From<String> for Directory {
    fn from(path: String) -> Self {
        Self::Relative(path)
    }
}
impl From<&str> for Directory {
    fn from(path: &str) -> Self {
        Self::Relative(path.into())
    }
}

impl Directory {
    pub fn path(&self) -> &str {
        match self {
            Self::Relative(path) | Self::Qualified { path, .. } => path,
        }
    }
    pub fn root(&self) -> Option<&str> {
        match self {
            Self::Qualified { root, .. } => root.as_deref(),
            _ => None,
        }
    }
    pub fn system(&self) -> bool {
        matches!(self, Self::Qualified { system: true, .. })
    }
    pub fn with_system(&self, system: bool) -> Self {
        Self::Qualified {
            path: self.path().into(),
            root: self.root().map(str::to_owned),
            system,
        }
    }
    pub fn validate(&self) -> Result<()> {
        crate::portable_path(self.path())?;
        ensure!(
            !self.path().contains([';', '\n', '\r']) && !self.path().contains("$<"),
            "Unsupported include directory characters"
        );
        if let Some(root) = self.root() {
            crate::text(root, "External include directory reference")?;
        }
        Ok(())
    }
    pub fn resolve(&self, source: &Path, bindings: &BTreeMap<String, PathBuf>) -> Result<PathBuf> {
        self.validate()?;
        let root = match self.root() {
            Some(id) => bindings
                .get(id)
                .with_context(|| {
                    format!("Locate the external include directory {id} on this machine")
                })?
                .canonicalize()?,
            None => source.canonicalize()?,
        };
        let path = root.join(self.path()).canonicalize().with_context(|| {
            format!(
                "Include directory is missing: {}",
                root.join(self.path()).display()
            )
        })?;
        ensure!(
            path.is_dir(),
            "Include directory is not a folder: {}",
            path.display()
        );
        ensure!(
            path.starts_with(&root),
            "This include directory points outside its root. Add it as an external directory: {}",
            path.display()
        );
        Ok(path)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectIncludes {
    #[serde(default)]
    pub roots: BTreeMap<String, String>,
    #[serde(default)]
    pub groups: BTreeMap<String, Group>,
}
impl ProjectIncludes {
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty() && self.groups.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Group {
    pub source_root: String,
    pub directories: Vec<Directory>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Binding {
    pub path: String,
    #[serde(default)]
    pub added_by_build_setup: bool,
}

pub fn settings(
    project: &BuildProject,
    configuration: &str,
    unit_id: &str,
) -> Result<native_cmake::Settings> {
    let unit = project
        .configurations
        .iter()
        .find(|item| item.id == configuration)
        .and_then(|item| item.units.iter().find(|unit| unit.id == unit_id))
        .context("Build target was removed")?;
    let mut settings = native_cmake::Settings::from_provider(&unit.provider)?;
    for target in &mut settings.targets {
        if let Some(id) = target.include_group.take() {
            let group = project
                .include_settings
                .groups
                .get(&id)
                .context("Shared include settings were removed")?;
            ensure!(
                group.source_root == unit.source_root,
                "Shared include directories belong to another source root"
            );
            ensure!(
                target.include_directories.is_empty(),
                "Choose shared include directories or a configuration override, not both"
            );
            target.include_directories = group.directories.clone();
        }
    }
    Ok(settings)
}

pub fn bind(
    settings: &mut native_cmake::Settings,
    project: &BuildProject,
    local: &LocalBindings,
) -> Result<()> {
    for target in &settings.targets {
        for directory in &target.include_directories {
            if let Some(id) = directory.root() {
                let label = project
                    .include_settings
                    .roots
                    .get(id)
                    .context("External include directory reference was removed")?;
                let binding = local.include_roots.get(id).with_context(|| {
                    format!("Locate external directory {label} on this machine")
                })?;
                settings
                    .include_bindings
                    .insert(id.into(), PathBuf::from(&binding.path));
            }
        }
    }
    Ok(())
}

pub fn set_directories(
    project: &mut BuildProject,
    configuration: &str,
    unit_id: &str,
    target_name: &str,
    directories: Vec<Directory>,
) -> Result<()> {
    for directory in &directories {
        directory.validate()?;
    }
    let unit = project
        .configurations
        .iter_mut()
        .find(|item| item.id == configuration)
        .and_then(|item| item.units.iter_mut().find(|unit| unit.id == unit_id))
        .context("Build target was removed")?;
    let mut settings = native_cmake::Settings::from_provider(&unit.provider)?;
    let target = settings
        .targets
        .iter_mut()
        .find(|target| target.name == target_name)
        .context("Application was removed")?;
    if let Some(group) = &target.include_group {
        project
            .include_settings
            .groups
            .get_mut(group)
            .context("Shared includes were removed")?
            .directories = directories;
    } else {
        target.include_directories = directories;
    }
    unit.provider.settings = serde_json::to_value(settings)?
        .as_object()
        .context("Native settings")?
        .clone();
    unit.provider.schema_version = unit.provider.schema_version.max(3);
    project.schema_version = crate::PROJECT_SCHEMA_VERSION;
    Ok(())
}

pub fn validate(project: &BuildProject) -> Result<()> {
    ensure!(
        project.schema_version >= 4 || project.include_settings.is_empty(),
        "Shared/external include directories require project schema version 4"
    );
    ensure!(
        project.include_settings.roots.len() <= 1024
            && project.include_settings.groups.len() <= 4096,
        "Too many include settings"
    );
    let check = |directories: &[Directory]| -> Result<()> {
        ensure!(directories.len() <= 4096, "Too many include directories");
        for directory in directories {
            directory.validate()?;
            if let Some(id) = directory.root() {
                ensure!(
                    project.include_settings.roots.contains_key(id),
                    "Unknown external include directory {id}"
                );
            }
        }
        Ok(())
    };
    for (id, label) in &project.include_settings.roots {
        crate::text(id, "External directory reference")?;
        crate::text(label, "External directory name")?;
    }
    for (id, group) in &project.include_settings.groups {
        crate::text(id, "Shared include reference")?;
        crate::portable_path(&group.source_root)?;
        check(&group.directories)?;
    }
    for configuration in &project.configurations {
        for unit in &configuration.units {
            if unit.provider.id != "native-cmake" {
                continue;
            }
            for target in settings(project, &configuration.id, &unit.id)?.targets {
                check(&target.include_directories)?;
            }
        }
    }
    Ok(())
}
