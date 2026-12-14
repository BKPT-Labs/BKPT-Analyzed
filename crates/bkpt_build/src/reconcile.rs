// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{BuildProject, Configuration, imports::Recipe};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Added,
    Unchanged,
    Changed,
    InputsChanged,
    BaselineMissing,
    RouteChanged,
    Removed,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Choice {
    Keep,
    MergeKeep,
    MergeSource,
    Detach,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub id: String,
    pub label: String,
    pub status: Status,
    pub conflicts: Vec<String>,
    pub current: Option<Configuration>,
    #[serde(rename = "source")]
    incoming: Option<Configuration>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Preview {
    pub rows: Vec<Row>,
    #[serde(skip)]
    recipe: Recipe,
    #[serde(skip)]
    base: BuildProject,
}

// Only fields created by the importer participate. Image bindings, scripts,
// extra units and machine-local choices never belong to generated metadata.
pub(crate) fn projection(configuration: &Configuration) -> Value {
    json!({"label":configuration.label,"unit":configuration.units.iter().find(|unit| unit.id == "main").map(|unit| json!({"label":unit.label,"sourceRoot":unit.source_root,"provider":unit.provider}))})
}

fn key(configuration: &Configuration) -> Option<(String, String, String, String)> {
    let origin = configuration.extra.get("importOrigin")?;
    let kind = origin["kind"].as_str()?;
    Some((
        kind.into(),
        origin["sourceRoot"].as_str()?.into(),
        if kind == "cmake" {
            origin["route"].as_str()?.into()
        } else {
            kind.into()
        },
        origin["configurationId"].as_str()?.into(),
    ))
}

impl Preview {
    pub fn new(recipe: &Recipe, project: &BuildProject) -> Result<Self> {
        let incoming = if !recipe.configurations.is_empty()
            && recipe
                .configurations
                .iter()
                .all(|configuration| configuration.hidden)
        {
            Vec::new()
        } else {
            recipe.configurations()?
        };
        let mut keys = BTreeSet::new();
        for configuration in &incoming {
            ensure!(
                keys.insert(key(configuration).context("Missing import identity")?),
                "Duplicate imported configuration identity"
            );
        }
        let mut rows = Vec::new();
        let mut occupied: BTreeSet<_> = project
            .configurations
            .iter()
            .map(|configuration| configuration.id.clone())
            .collect();
        for mut next in incoming {
            let matches: Vec<_> = project
                .configurations
                .iter()
                .filter(|existing| key(existing) == key(&next))
                .collect();
            if matches.is_empty() {
                let original = next.id.clone();
                let mut suffix = 2;
                while occupied.contains(&next.id) {
                    next.id = format!("{original}-{suffix}");
                    suffix += 1;
                }
                occupied.insert(next.id.clone());
                rows.push(Row {
                    id: next.id.clone(),
                    label: next.label.clone(),
                    status: Status::Added,
                    conflicts: Vec::new(),
                    current: None,
                    incoming: Some(next),
                });
                continue;
            }
            for existing in matches {
                let origin = &existing.extra["importOrigin"];
                let fresh = &next.extra["importOrigin"];
                let status = if origin["route"] != fresh["route"] {
                    Status::RouteChanged
                } else if origin.get("baseline").is_none() {
                    Status::BaselineMissing
                } else if origin["baseline"] != fresh["baseline"] {
                    Status::Changed
                } else if origin["inputs"] != fresh["inputs"] {
                    Status::InputsChanged
                } else {
                    Status::Unchanged
                };
                let mut conflicts = Vec::new();
                merge(
                    origin.get("baseline"),
                    Some(&projection(existing)),
                    Some(&projection(&next)),
                    "",
                    false,
                    &mut conflicts,
                );
                rows.push(Row {
                    id: existing.id.clone(),
                    label: existing.label.clone(),
                    status,
                    conflicts,
                    current: Some(existing.clone()),
                    incoming: Some(next.clone()),
                });
            }
        }
        for existing in &project.configurations {
            if let Some((kind, root, namespace, id)) = key(existing)
                && kind == recipe.kind
                && root == recipe.source_root
                && !keys.contains(&(kind, root, namespace, id))
            {
                rows.push(Row {
                    id: existing.id.clone(),
                    label: existing.label.clone(),
                    status: Status::Removed,
                    conflicts: Vec::new(),
                    current: Some(existing.clone()),
                    incoming: None,
                });
            }
        }
        ensure!(rows.len() <= 512, "Too many reconciliation rows");
        Ok(Self {
            rows,
            recipe: recipe.clone(),
            base: project.clone(),
        })
    }

    /// Call off the UI thread; applying only changes the returned draft.
    pub fn apply(
        &self,
        root: &Path,
        current: &BuildProject,
        choices: &BTreeMap<String, Choice>,
    ) -> Result<BuildProject> {
        ensure!(
            current == &self.base,
            "Project draft changed after preview; inspect again"
        );
        self.recipe.verify_unchanged(root)?;
        ensure!(
            choices
                .keys()
                .all(|id| self.rows.iter().any(|row| &row.id == id)),
            "Unknown reconciliation choice"
        );
        let mut project = current.clone();
        for row in &self.rows {
            let choice = choices.get(&row.id).copied().unwrap_or(Choice::Keep);
            if choice == Choice::Keep {
                continue;
            }
            let existing = project
                .configurations
                .iter_mut()
                .find(|configuration| configuration.id == row.id);
            if choice == Choice::Detach {
                ensure!(
                    row.status == Status::Removed,
                    "Detach is only available for removed source configurations"
                );
                existing
                    .context("Missing removed configuration")?
                    .extra
                    .remove("importOrigin");
                continue;
            }
            let next = row
                .incoming
                .as_ref()
                .context("Removed configurations can only be kept or detached")?;
            if let Some(existing) = existing {
                let merged = merge(
                    existing.extra["importOrigin"].get("baseline"),
                    Some(&projection(existing)),
                    Some(&projection(next)),
                    "",
                    choice == Choice::MergeSource,
                    &mut Vec::new(),
                )
                .context("Missing merge projection")?;
                existing.label = merged["label"]
                    .as_str()
                    .context("Invalid configuration label")?
                    .into();
                if !merged["unit"].is_null() {
                    ensure!(
                        existing.units.iter().any(|unit| unit.id == "main"),
                        "Imported build unit main was removed or renamed. Restore its ID before replacing source fields, or keep your conflicting fields."
                    );
                    let unit = existing
                        .units
                        .iter_mut()
                        .find(|unit| unit.id == "main")
                        .context("Missing main unit")?;
                    unit.label = merged["unit"]["label"]
                        .as_str()
                        .context("Invalid unit label")?
                        .into();
                    unit.source_root = merged["unit"]["sourceRoot"]
                        .as_str()
                        .context("Invalid source root")?
                        .into();
                    unit.provider = serde_json::from_value(merged["unit"]["provider"].clone())?;
                }
                let origin = existing
                    .extra
                    .get_mut("importOrigin")
                    .and_then(Value::as_object_mut)
                    .context("Missing import origin")?;
                for field in [
                    "kind",
                    "sourceRoot",
                    "configurationId",
                    "route",
                    "inputs",
                    "baseline",
                ] {
                    if let Some(value) = next.extra["importOrigin"].get(field) {
                        origin.insert(field.into(), value.clone());
                    }
                }
            } else {
                ensure!(
                    row.status == Status::Added,
                    "Configuration vanished after preview"
                );
                project.configurations.push(next.clone());
            }
        }
        project.validate()?;
        Ok(project)
    }
}

fn merge(
    base: Option<&Value>,
    current: Option<&Value>,
    next: Option<&Value>,
    path: &str,
    use_source: bool,
    conflicts: &mut Vec<String>,
) -> Option<Value> {
    if current == base || current == next {
        return next.cloned();
    }
    if next == base {
        return current.cloned();
    }
    if let (Some(Value::Object(base)), Some(Value::Object(current)), Some(Value::Object(next))) =
        (base, current, next)
    {
        // A provider change may also change what sourceRoot means (for example,
        // an Eclipse subproject versus a copied dependency closure).
        let coupled_root = path == "/unit"
            && (base.get("sourceRoot") != current.get("sourceRoot")
                || base.get("sourceRoot") != next.get("sourceRoot"))
            && ["id", "schemaVersion"].iter().any(|key| {
                base.get("provider").and_then(|value| value.get(key))
                    != current.get("provider").and_then(|value| value.get(key))
                    || base.get("provider").and_then(|value| value.get(key))
                        != next.get("provider").and_then(|value| value.get(key))
            });
        if !coupled_root
            && (!path.ends_with("/provider")
                || (base.get("id") == current.get("id")
                    && base.get("id") == next.get("id")
                    && base.get("schemaVersion") == current.get("schemaVersion")
                    && base.get("schemaVersion") == next.get("schemaVersion")))
        {
            let keys: BTreeSet<_> = base
                .keys()
                .chain(current.keys())
                .chain(next.keys())
                .collect();
            let mut result = serde_json::Map::new();
            for name in keys {
                if let Some(value) = merge(
                    base.get(name),
                    current.get(name),
                    next.get(name),
                    &format!("{path}/{name}"),
                    use_source,
                    conflicts,
                ) {
                    result.insert(name.clone(), value);
                }
            }
            return Some(Value::Object(result));
        }
    }
    conflicts.push(if path.is_empty() {
        "Imported fields (no previous baseline)".into()
    } else {
        path.into()
    });
    if use_source {
        next.cloned()
    } else {
        current.cloned()
    }
}
