// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const MAX_OBJECT_BYTES: usize = 8 * 1024 * 1024;
const MAX_REPLY_BYTES: usize = 64 * 1024 * 1024;
pub const CLIENT_QUERY_FILE: &str = ".cmake/api/v1/query/client-bkpt/codemodel-v2";

/// A passive view of one caller-selected index. It proves neither a successful
/// build nor freshness; the operation service must establish both independently.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub codemodel_minor: u32,
    pub source_root: String,
    pub build_root: String,
    pub configuration: String,
    pub configuration_names: Vec<String>,
    pub targets: BTreeMap<String, Target>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub name_on_disk: Option<String>,
    #[serde(default)]
    pub artifacts: Vec<Artifact>,
    #[serde(default)]
    pub sources: Vec<Source>,
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
    #[serde(default)]
    pub compile_groups: Vec<CompileGroup>,
    pub paths: Option<TargetPaths>,
    pub link: Option<Link>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TargetPaths {
    pub source: String,
    pub build: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompileGroup {
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub source_indexes: Vec<usize>,
    #[serde(default)]
    pub compile_command_fragments: Vec<Fragment>,
    #[serde(default)]
    pub includes: Vec<Include>,
    #[serde(default)]
    pub defines: Vec<Define>,
    pub sysroot: Option<Sysroot>,
    #[serde(default)]
    pub precompile_headers: Vec<Value>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Fragment {
    pub fragment: String,
    #[serde(default)]
    pub role: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Include {
    pub path: String,
    #[serde(default)]
    pub is_system: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Define {
    pub define: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Sysroot {
    pub path: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    #[serde(default)]
    pub command_fragments: Vec<Fragment>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Artifact {
    /// Relative to the codemodel build root, or absolute. Not evidence of existence.
    pub path: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    /// Relative to the codemodel source root, or absolute for external sources.
    pub path: String,
    pub compile_group_index: Option<usize>,
    #[serde(default)]
    pub is_generated: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Dependency {
    pub id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Membership {
    Compiled,
    /// Could be a header or HEADER_FILE_ONLY input; this is not an exclusion flag.
    Listed,
    /// Absence is not proof of exclusion: headers and custom tools may be unlisted.
    NotListed,
}

#[derive(Deserialize)]
struct CodeModel {
    kind: String,
    version: Version,
    paths: Roots,
    configurations: Vec<Configuration>,
}

#[derive(Deserialize)]
struct Version {
    major: u32,
    #[serde(default)]
    minor: u32,
}

#[derive(Deserialize)]
struct Roots {
    source: String,
    build: String,
}

#[derive(Deserialize)]
struct Configuration {
    name: String,
    #[serde(default)]
    targets: Vec<TargetReference>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetReference {
    id: String,
    name: String,
    json_file: String,
}

impl Snapshot {
    /// The loader must read only within the selected reply directory, enforce the
    /// supplied byte limit before allocating, and reject symlink escapes.
    pub fn read(
        index: &[u8],
        configuration: &str,
        mut read_reply: impl FnMut(&str, usize) -> Result<Vec<u8>>,
    ) -> Result<Self> {
        let mut total = index.len();
        let index: Value = decode(index)?;
        let reference = index.pointer("/reply/client-bkpt/codemodel-v2").context(
            "CMake has no reply to BKPT's codemodel query; configure with the client query first",
        )?;
        ensure!(
            reference.get("kind").and_then(Value::as_str) == Some("codemodel")
                && reference.pointer("/version/major").and_then(Value::as_u64) == Some(2),
            "Unsupported or failed CMake codemodel reply"
        );
        let file = reference
            .get("jsonFile")
            .and_then(Value::as_str)
            .context("Missing CMake codemodel file")?;
        let model: CodeModel = read_object(file, &mut total, &mut read_reply)?;
        ensure!(
            model.kind == "codemodel" && model.version.major == 2,
            "Unsupported CMake codemodel version"
        );
        crate::text(&model.paths.source, "CMake source root")?;
        crate::text(&model.paths.build, "CMake build root")?;
        ensure!(
            model.configurations.len() <= 256,
            "Too many CMake configurations"
        );
        let configuration_names: Vec<_> = model
            .configurations
            .iter()
            .map(|item| item.name.clone())
            .collect();
        ensure!(
            configuration_names.iter().collect::<BTreeSet<_>>().len() == configuration_names.len(),
            "Duplicate CMake configuration names"
        );
        let selected = model.configurations.into_iter().find(|item| item.name == configuration)
            .ok_or_else(|| anyhow::anyhow!("CMake configuration {configuration:?} is unavailable; available: {configuration_names:?}"))?;
        ensure!(selected.targets.len() <= 4096, "Too many CMake targets");
        let mut targets = BTreeMap::new();
        for reference in selected.targets {
            let target: Target = read_object(&reference.json_file, &mut total, &mut read_reply)?;
            ensure!(
                target.id == reference.id && target.name == reference.name,
                "CMake target identity mismatch in {}",
                reference.json_file
            );
            for source in &target.sources {
                crate::text(&source.path, "CMake source path")?;
                if let Some(index) = source.compile_group_index {
                    ensure!(
                        index < target.compile_groups.len(),
                        "Invalid compile group for {} in {}",
                        source.path,
                        target.name
                    );
                }
            }
            for artifact in &target.artifacts {
                crate::text(&artifact.path, "CMake artifact path")?;
            }
            for (group_index, group) in target.compile_groups.iter().enumerate() {
                let mut seen = BTreeSet::new();
                for index in &group.source_indexes {
                    ensure!(
                        seen.insert(index)
                            && target.sources.get(*index).is_some_and(|source| {
                                source.compile_group_index == Some(group_index)
                            }),
                        "Invalid source index in compile group for {}",
                        target.name
                    );
                }
            }
            ensure!(
                targets.insert(target.id.clone(), target).is_none(),
                "Duplicate CMake target ID {}",
                reference.id
            );
        }
        for target in targets.values() {
            for dependency in &target.dependencies {
                ensure!(
                    targets.contains_key(&dependency.id),
                    "CMake target {} has unresolved dependency {}",
                    target.name,
                    dependency.id
                );
            }
        }
        Ok(Self {
            codemodel_minor: model.version.minor,
            source_root: model.paths.source,
            build_root: model.paths.build,
            configuration: selected.name,
            configuration_names,
            targets,
        })
    }

    /// Compare File API path spellings. Host path canonicalization and stale-state
    /// detection belong to the caller; this does not change the build recipe.
    pub fn membership(&self, target_id: &str, source_path: &str) -> Result<Membership> {
        let target = self
            .targets
            .get(target_id)
            .with_context(|| format!("Unknown CMake target {target_id}"))?;
        let mut membership = Membership::NotListed;
        // CMake dependencies include order-only edges to other images and host
        // generators. They cannot establish source membership in this image.
        for source in target
            .sources
            .iter()
            .filter(|source| source.path == source_path)
        {
            if source.compile_group_index.is_some() {
                return Ok(Membership::Compiled);
            }
            membership = Membership::Listed;
        }
        Ok(membership)
    }

    /// CMake image selectors are logical target names, not transient File API IDs.
    /// nameOnDisk identifies the primary output when debug/import artifacts exist.
    pub fn executable_artifact(&self, target_name: &str) -> Result<(&Target, &Artifact)> {
        let mut matches = self
            .targets
            .values()
            .filter(|target| target.name == target_name);
        let target = matches
            .next()
            .with_context(|| format!("Unknown CMake target {target_name}"))?;
        ensure!(
            matches.next().is_none(),
            "Ambiguous CMake target {target_name}"
        );
        ensure!(
            target.kind == "EXECUTABLE",
            "CMake target {target_name} is not an executable image"
        );
        let artifact = if let Some(name) = &target.name_on_disk {
            let matches: Vec<_> = target
                .artifacts
                .iter()
                .filter(|artifact| artifact.path.rsplit('/').next() == Some(name.as_str()))
                .collect();
            ensure!(
                matches.len() == 1,
                "CMake target {target_name} has no unique primary artifact {name}"
            );
            matches[0]
        } else {
            let [artifact] = target.artifacts.as_slice() else {
                anyhow::bail!(
                    "CMake target {target_name} needs an unambiguous executable artifact; found {}",
                    target.artifacts.len()
                );
            };
            artifact
        };
        Ok((target, artifact))
    }
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    ensure!(
        bytes.len() <= MAX_OBJECT_BYTES,
        "CMake reply object exceeds 8 MiB"
    );
    serde_json::from_slice(bytes).context("Invalid CMake reply JSON")
}

fn read_object<T: serde::de::DeserializeOwned>(
    file: &str,
    total: &mut usize,
    loader: &mut impl FnMut(&str, usize) -> Result<Vec<u8>>,
) -> Result<T> {
    ensure!(
        !file.is_empty()
            && file.len() <= 255
            && file.ends_with(".json")
            && !file.contains(['/', '\\', ':'])
            && !file.chars().any(char::is_control),
        "Invalid CMake reply filename {file:?}"
    );
    let limit = MAX_OBJECT_BYTES.min(MAX_REPLY_BYTES.saturating_sub(*total));
    ensure!(limit > 0, "CMake reply exceeds 64 MiB");
    let bytes = loader(file, limit)?;
    ensure!(bytes.len() <= limit, "CMake reply exceeds its byte budget");
    *total += bytes.len();
    decode(&bytes).with_context(|| format!("Cannot read CMake reply {file}"))
}
