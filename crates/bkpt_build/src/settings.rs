// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{BuildProject, LOCAL_SCHEMA_VERSION, LocalBindings, PROJECT_SCHEMA_VERSION};
use anyhow::{Context as _, Result, ensure};
use serde_json::{Map, Value};
pub const MAX_SETTINGS_BYTES: usize = 1024 * 1024;
pub const FILE_NAME: &str = "bkpt.json";

pub fn path(root: &std::path::Path) -> std::path::PathBuf {
    root.join(".bkpt").join(FILE_NAME)
}

#[derive(Clone, Debug)]
pub struct SettingsDocument {
    root: Map<String, Value>,
}

impl SettingsDocument {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= MAX_SETTINGS_BYTES, "Settings exceed 1 MiB");
        let root = serde_json::from_slice(bytes).context("Invalid settings object")?;
        let document = Self { root };
        document.build()?;
        Ok(document)
    }

    pub fn project(&self) -> Result<Option<BuildProject>> {
        let Some(value) = self.block("project")? else {
            return Ok(None);
        };
        version(value, PROJECT_SCHEMA_VERSION, "project")?;
        let project: BuildProject =
            serde_json::from_value(value.clone()).context("Invalid build.project")?;
        project.validate()?;
        Ok(Some(project))
    }

    pub fn local(&self) -> Result<Option<LocalBindings>> {
        let Some(value) = self.block("local")? else {
            return Ok(None);
        };
        version(value, LOCAL_SCHEMA_VERSION, "local")?;
        let bindings: LocalBindings =
            serde_json::from_value(value.clone()).context("Invalid build.local")?;
        Ok(Some(bindings))
    }

    pub fn resolve(&self) -> Result<ResolvedSettings> {
        let project = self.project()?;
        let inspect = || -> Result<LocalResolution> {
            let Some(bindings) = self.local()? else { return Ok(LocalResolution::Absent) };
            bindings.validate_for(project.as_ref().context("build.local requires build.project")?)?;
            Ok(LocalResolution::Valid(bindings))
        };
        let local = match inspect() {
            Ok(local) => local,
            Err(error) => LocalResolution::NeedsReconciliation {
                reason: format!("{error:#}"),
                raw: self.block("local")?.cloned(),
            },
        };
        Ok(ResolvedSettings { project, local })
    }

    /// Validate both blocks before replacing either. An invalid record may only
    /// be replaced after the user reviewed those exact contents.
    pub fn with_build(
        &self,
        project: &BuildProject,
        local: &LocalBindings,
        reviewed: Option<&Value>,
    ) -> Result<Vec<u8>> {
        let current = self.resolve()?;
        if reviewed.is_some() || matches!(current.local, LocalResolution::NeedsReconciliation { .. }) {
            ensure!(reviewed.is_some() && self.block("local")? == reviewed,
                "Review the current build paths before replacing them");
        }
        local.validate_for(project)?;
        let mut root = self.root.clone();
        let build = root.entry("build").or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut().context("Build settings must contain an object")?;
        build.insert("project".into(), serde_json::to_value(project)?);
        build.insert("local".into(), serde_json::to_value(local)?);
        let mut bytes = serde_json::to_vec_pretty(&root)?;
        bytes.push(b'\n');
        ensure!(bytes.len() <= MAX_SETTINGS_BYTES, "Settings exceed 1 MiB");
        Ok(bytes)
    }

    fn build(&self) -> Result<Option<&Map<String, Value>>> {
        self.root
            .get("build")
            .map(|value| {
                value
                    .as_object()
                    .context("Build settings must contain an object")
            })
            .transpose()
    }

    fn block(&self, name: &str) -> Result<Option<&Value>> {
        Ok(self.build()?.and_then(|build| build.get(name)))
    }


}

fn version(value: &Value, expected: u32, block: &str) -> Result<()> {
    let version = value
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .with_context(|| format!("build.{block} requires an integer schemaVersion"))?;
    ensure!(
        version == u64::from(expected)
            || (block == "project" && (1..=u64::from(expected)).contains(&version)),
        "Unsupported build {block} schema version {version}; expected {expected}"
    );
    Ok(())
}

#[derive(Clone, Debug)]
pub struct ResolvedSettings {
    pub project: Option<BuildProject>,
    pub local: LocalResolution,
}

#[derive(Clone, Debug)]
pub enum LocalResolution {
    Absent,
    Valid(LocalBindings),
    NeedsReconciliation { reason: String, raw: Option<Value> },
}

impl LocalResolution {
    pub fn valid(&self) -> Option<&LocalBindings> {
        if let Self::Valid(bindings) = self {
            Some(bindings)
        } else {
            None
        }
    }
}
