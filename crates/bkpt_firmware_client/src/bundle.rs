// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

pub mod catalog;

const MANIFEST: &str = "bundle.json";
const ROUTES: &str = "routes.json";
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ROUTES_BYTES: u64 = 1024 * 1024;
/// Files an earlier in-place initialization may have written inside the bundle.
const GENERATED: [&str; 3] = [
    "runtime/bkpt-fw.json",
    "runtime/agent.json",
    "runtime/environment.json",
];

#[derive(Clone, Debug, Deserialize)]
struct Manifest {
    schema: u32,
    id: String,
    #[serde(default)]
    distribution: String,
    #[serde(default)]
    qualification: Vec<String>,
    files: Vec<FileEntry>,
}

#[derive(Clone, Debug, Deserialize)]
struct FileEntry {
    path: String,
    sha256: String,
    bytes: u64,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Routes {
    schema: u32,
    #[serde(default)]
    db: Option<String>,
    #[serde(default)]
    foundations: Option<String>,
    #[serde(default)]
    asset_roots: BTreeMap<String, String>,
    #[serde(default)]
    knowledge_corpora: BTreeMap<String, String>,
    #[serde(default)]
    board_corpora: BTreeMap<String, String>,
    #[serde(default)]
    architecture_catalogs: BTreeMap<String, String>,
    #[serde(default)]
    device_catalogs: BTreeMap<String, String>,
    #[serde(default)]
    component_catalogs: BTreeMap<String, String>,
}

/// A producer-built firmware bundle: tools, catalogs, foundations and SDK
/// assets whose bytes are bound by the bundle's own inventory.
#[derive(Clone, Debug)]
pub struct Bundle {
    root: PathBuf,
    id: String,
    distribution: String,
    qualification: Vec<String>,
    manifest_sha256: String,
    files: BTreeMap<String, FileEntry>,
    routes: Routes,
}

/// Build tools the bundle does not carry. Each is optional so discovery and
/// project assembly stay usable before a compiler is installed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Toolchain {
    pub cmake: Option<PathBuf>,
    pub compiler_bin: Option<PathBuf>,
    pub ninja_bin: Option<PathBuf>,
}

/// Model selection for the native agent. Credentials never pass through here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModel {
    pub provider: String,
    pub model: String,
}

/// Resolved configuration written outside the bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runtime {
    pub directory: PathBuf,
    pub firmware_tool: PathBuf,
    pub firmware_config: PathBuf,
    pub agent_tool: Option<PathBuf>,
    pub agent_config: Option<PathBuf>,
    pub plugin_directory: Option<PathBuf>,
}

/// What each step of the workflow still needs, phrased for the user.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Readiness {
    pub discovery: Vec<String>,
    pub assembly: Vec<String>,
    pub build: Vec<String>,
    pub native_agent: Vec<String>,
}

fn executable(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}

/// Bundle paths are written by the producer with either separator. A safe path
/// is relative, has no empty, `.` or `..` segment and names no drive or stream.
fn normalized(relative: &str) -> Result<String> {
    ensure!(!relative.is_empty(), "Empty bundle path");
    let mut segments = Vec::new();
    for segment in relative.split(['/', '\\']) {
        ensure!(
            !segment.is_empty() && segment != "." && segment != ".." && !segment.contains(':'),
            "Unsafe bundle path: {relative}"
        );
        segments.push(segment);
    }
    Ok(segments.join("/"))
}

fn key(relative: &str) -> String {
    // Windows resolves names case-insensitively; two spellings must not name one file twice.
    if cfg!(windows) {
        relative.to_lowercase()
    } else {
        relative.to_owned()
    }
}

fn is_link(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = fs::File::open(path).with_context(|| format!("Open {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "{} is too large", path.display());
    Ok(bytes)
}

fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut file = fs::File::open(path).with_context(|| format!("Open {}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut total = 0u64;
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(buffer.get(..count).unwrap_or_default());
        total += count as u64;
    }
    Ok((format!("{:x}", digest.finalize()), total))
}

/// The CMake a previous `write_runtime` gave the agent, while it still exists.
fn previous_cmake(agent_config: &Path) -> Option<PathBuf> {
    let bytes = fs::read(agent_config).ok()?;
    let config: Value = serde_json::from_slice(&bytes).ok()?;
    let cmake = PathBuf::from(config.get("firmware_cmake")?.as_str()?);
    cmake.is_file().then_some(cmake)
}

fn write_atomic(path: &Path, value: &Value) -> Result<()> {
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    // The view and an agent command can resolve the same bundle at once. The
    // usual case writes nothing; otherwise each writer stages its own file.
    if fs::read_to_string(path).is_ok_and(|current| current == text) {
        return Ok(());
    }
    static NEXT_STAGING: AtomicU64 = AtomicU64::new(0);
    let staging = path.with_extension(format!(
        "json.{}-{}.tmp",
        std::process::id(),
        NEXT_STAGING.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&staging, text).with_context(|| format!("Write {}", staging.display()))?;
    fs::rename(&staging, path)
        .or_else(|error| {
            fs::remove_file(&staging)?;
            Err(error)
        })
        .with_context(|| format!("Publish {}", path.display()))
}

impl Bundle {
    /// Reads and validates the manifest and route template. File bytes are not
    /// hashed here; call [`Bundle::verify`] before trusting the contents.
    pub fn open(root: &Path) -> Result<Self> {
        ensure!(root.is_absolute(), "Select an absolute bundle directory");
        let metadata = fs::symlink_metadata(root)
            .with_context(|| format!("Bundle directory {} is not available", root.display()))?;
        ensure!(
            metadata.is_dir() && !is_link(&metadata),
            "The bundle must be an ordinary directory"
        );
        let manifest_bytes = read_bounded(&root.join(MANIFEST), MAX_MANIFEST_BYTES)?;
        let manifest: Manifest =
            serde_json::from_slice(&manifest_bytes).context("Read the bundle manifest")?;
        ensure!(
            manifest.schema == 1 && !manifest.id.is_empty() && !manifest.files.is_empty(),
            "Unsupported or empty bundle manifest"
        );
        ensure!(
            manifest
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
            "Bundle ID contains unsupported characters"
        );
        let mut files = BTreeMap::new();
        for mut entry in manifest.files {
            entry.path = normalized(&entry.path)?;
            ensure!(
                entry.sha256.len() == 64
                    && entry
                        .sha256
                        .chars()
                        .all(|c| matches!(c, '0'..='9' | 'a'..='f')),
                "Invalid hash for {}",
                entry.path
            );
            let duplicate = files.insert(key(&entry.path), entry.clone());
            ensure!(duplicate.is_none(), "Duplicate bundle path: {}", entry.path);
        }
        let firmware_tool = format!("bin/{}", executable("bkpt-fw"));
        for required in [ROUTES, firmware_tool.as_str()] {
            ensure!(
                files.contains_key(&key(required)),
                "Required file is not hash-bound: {required}"
            );
        }
        let routes: Routes =
            serde_json::from_slice(&read_bounded(&root.join(ROUTES), MAX_ROUTES_BYTES)?)
                .context("Read the bundle route template")?;
        ensure!(routes.schema == 1, "Unsupported route template");
        Ok(Self {
            root: root.to_path_buf(),
            id: manifest.id,
            distribution: manifest.distribution,
            qualification: manifest.qualification,
            manifest_sha256: format!("{:x}", Sha256::digest(&manifest_bytes)),
            files,
            routes,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn distribution(&self) -> &str {
        &self.distribution
    }
    pub fn qualification(&self) -> &[String] {
        &self.qualification
    }
    pub fn manifest_sha256(&self) -> &str {
        &self.manifest_sha256
    }
    pub fn file_count(&self) -> usize {
        self.files.len()
    }
    pub fn architecture_catalogs(&self) -> impl Iterator<Item = &str> {
        self.routes.architecture_catalogs.keys().map(String::as_str)
    }
    pub fn knowledge_corpora(&self) -> impl Iterator<Item = &str> {
        self.routes.knowledge_corpora.keys().map(String::as_str)
    }

    fn listed(&self, relative: &str) -> Result<PathBuf> {
        let relative = normalized(relative)?;
        ensure!(
            self.files.contains_key(&key(&relative)),
            "Route file is not hash-bound: {relative}"
        );
        Ok(self.root.join(relative))
    }

    fn listed_tool(&self, name: &str) -> Option<PathBuf> {
        self.listed(&format!("bin/{}", executable(name))).ok()
    }

    /// The Claude Code plugin, when the bundle carries one.
    pub fn plugin_directory(&self) -> Option<PathBuf> {
        self.files
            .contains_key(&key("claude-code/.claude-plugin/plugin.json"))
            .then(|| self.root.join("claude-code"))
    }

    /// Visits every file under the bundle root, refusing links and anything
    /// the inventory does not list.
    fn walk(
        &self,
        cancelled: &AtomicBool,
        visit: &mut dyn FnMut(&str, &fs::Metadata) -> Result<()>,
    ) -> Result<()> {
        let allowed: BTreeSet<String> = GENERATED
            .iter()
            .chain([MANIFEST].iter())
            .map(|path| key(path))
            .collect();
        let mut pending = vec![(self.root.clone(), String::new())];
        while let Some((directory, prefix)) = pending.pop() {
            ensure!(!cancelled.load(Ordering::Relaxed), "Bundle check cancelled");
            for entry in fs::read_dir(&directory)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let relative = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                let metadata = fs::symlink_metadata(entry.path())?;
                ensure!(!is_link(&metadata), "Link inside the bundle: {relative}");
                if metadata.is_dir() {
                    pending.push((entry.path(), relative));
                } else if !allowed.contains(&key(&relative)) {
                    ensure!(
                        self.files.contains_key(&key(&relative)),
                        "Unlisted file inside the bundle: {relative}"
                    );
                    visit(&relative, &metadata)?;
                }
            }
        }
        Ok(())
    }

    /// Cheap fingerprint of the whole folder: which files exist, their sizes
    /// and modification times. A bundle that was already hashed is not hashed
    /// again while this is unchanged. An added file, a link or a changed size
    /// or time forces a new hash; a deliberate replacement that preserves both
    /// is not noticed, which matches what the hash itself protects against
    /// (accidents, not an attacker who can write beside the application).
    pub fn stat_fingerprint(&self) -> Result<String> {
        let mut seen: BTreeMap<String, (u64, u128)> = BTreeMap::new();
        self.walk(&AtomicBool::new(false), &mut |relative, metadata| {
            let modified = metadata
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default();
            seen.insert(key(relative), (metadata.len(), modified));
            Ok(())
        })?;
        let mut digest = Sha256::new();
        digest.update(self.manifest_sha256.as_bytes());
        digest.update(self.root.to_string_lossy().as_bytes());
        for (name, entry) in &self.files {
            let (bytes, modified) = seen
                .get(name)
                .with_context(|| format!("Missing bundle file: {}", entry.path))?;
            digest.update(name.as_bytes());
            digest.update(bytes.to_le_bytes());
            digest.update(modified.to_le_bytes());
        }
        Ok(format!("{:x}", digest.finalize()))
    }

    /// Hashes every listed file and rejects anything the inventory does not
    /// list. This detects accidental or partial changes, not publisher identity.
    pub fn verify(&self, cancelled: &AtomicBool) -> Result<()> {
        for entry in self.files.values() {
            ensure!(!cancelled.load(Ordering::Relaxed), "Bundle check cancelled");
            let path = self.root.join(&entry.path);
            let metadata = fs::symlink_metadata(&path)
                .with_context(|| format!("Missing bundle file: {}", entry.path))?;
            ensure!(
                metadata.is_file() && !is_link(&metadata),
                "Bundle file is not an ordinary file: {}",
                entry.path
            );
            let (sha256, bytes) = sha256_file(&path)?;
            ensure!(
                bytes == entry.bytes && sha256 == entry.sha256,
                "Bundle file changed: {}",
                entry.path
            );
        }
        self.walk(cancelled, &mut |_, _| Ok(()))
    }

    fn resolved_map(&self, map: &BTreeMap<String, String>) -> Result<Map<String, Value>> {
        map.iter()
            .map(|(id, relative)| Ok((id.clone(), json!(self.listed(relative)?))))
            .collect()
    }

    fn resolved_roots(&self) -> Result<Map<String, Value>> {
        self.routes
            .asset_roots
            .iter()
            .map(|(id, relative)| {
                let path = self.root.join(normalized(relative)?);
                ensure!(path.is_dir(), "Missing asset root: {relative}");
                Ok((id.clone(), json!(path)))
            })
            .collect()
    }

    /// The route configuration with absolute paths into this bundle.
    fn firmware_config(&self) -> Result<Value> {
        let mut config = Map::new();
        config.insert("schema".into(), json!(1));
        if let Some(db) = &self.routes.db {
            config.insert("db".into(), json!(self.listed(db)?));
        }
        if let Some(foundations) = &self.routes.foundations {
            config.insert("foundations".into(), json!(self.listed(foundations)?));
        }
        config.insert("asset_roots".into(), Value::Object(self.resolved_roots()?));
        for (name, map) in [
            ("knowledge_corpora", &self.routes.knowledge_corpora),
            ("architecture_catalogs", &self.routes.architecture_catalogs),
            ("device_catalogs", &self.routes.device_catalogs),
            ("component_catalogs", &self.routes.component_catalogs),
        ] {
            config.insert(name.into(), Value::Object(self.resolved_map(map)?));
        }
        if !self.routes.board_corpora.is_empty() {
            config.insert("board_corpora".into(), json!(self.routes.board_corpora));
        }
        Ok(Value::Object(config))
    }

    fn agent_config(
        &self,
        firmware: &Value,
        state: &Path,
        toolchain: &Toolchain,
        model: &AgentModel,
    ) -> Result<Value> {
        let corpora: Vec<Value> = firmware["knowledge_corpora"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(id, path)| json!({"id": id, "path": path}))
            .collect();
        let mut config = Map::new();
        config.insert("state_dir".into(), json!(state));
        config.insert(
            "firmware_tool".into(),
            json!(self.listed(&format!("bin/{}", executable("bkpt-fw")))?),
        );
        config.insert("provider".into(), json!(model.provider));
        config.insert("model".into(), json!(model.model));
        if let Some(cmake) = &toolchain.cmake {
            config.insert("firmware_cmake".into(), json!(cmake));
        }
        config.insert("corpora".into(), json!(corpora));
        if let Some(foundations) = firmware.get("foundations") {
            config.insert("foundation_catalog".into(), foundations.clone());
        }
        for name in [
            "asset_roots",
            "architecture_catalogs",
            "component_catalogs",
            "device_catalogs",
        ] {
            config.insert(name.into(), firmware[name].clone());
        }
        if let Some(boards) = firmware.get("board_corpora") {
            config.insert("board_corpora".into(), boards.clone());
            config.insert("automatic_target_routing".into(), json!(true));
        }
        config.insert("workflow".into(), json!("embedded"));
        config.insert("max_tool_chars".into(), json!(24000));
        config.insert("architecture_planning_view".into(), json!(true));
        config.insert("completion_mode".into(), json!("compact"));
        Ok(Value::Object(config))
    }

    /// Writes resolved configuration under `data_directory`, never inside the
    /// bundle, so an installed bundle stays byte-identical to its inventory.
    /// With `keep_previous_cmake`, the CMake an earlier write gave the agent
    /// stays: a caller that could not rank the installations by version must
    /// not replace a choice that was ranked.
    pub fn write_runtime(
        &self,
        data_directory: &Path,
        toolchain: &Toolchain,
        model: &AgentModel,
        keep_previous_cmake: bool,
    ) -> Result<Runtime> {
        ensure!(
            data_directory.is_absolute(),
            "The data directory must be absolute"
        );
        let short_hash = self.manifest_sha256.get(..12).unwrap_or_default();
        let directory = data_directory.join(format!("{}-{short_hash}", self.id));
        fs::create_dir_all(&directory)
            .with_context(|| format!("Create {}", directory.display()))?;
        let firmware = self.firmware_config()?;
        let firmware_config = directory.join("bkpt-fw.json");
        write_atomic(&firmware_config, &firmware)?;
        let agent_tool = self.listed_tool("bkpt-ai");
        let agent_config = match &agent_tool {
            Some(_) => {
                let path = directory.join("agent.json");
                let state = directory.join("agent-state");
                let mut toolchain = toolchain.clone();
                if keep_previous_cmake && let Some(previous) = previous_cmake(&path) {
                    toolchain.cmake = Some(previous);
                }
                write_atomic(
                    &path,
                    &self.agent_config(&firmware, &state, &toolchain, model)?,
                )?;
                Some(path)
            }
            None => None,
        };
        Ok(Runtime {
            directory,
            firmware_tool: self.listed(&format!("bin/{}", executable("bkpt-fw")))?,
            firmware_config,
            agent_tool,
            agent_config,
            plugin_directory: self.plugin_directory(),
        })
    }

    /// Reports what is still missing for each workflow step.
    pub fn readiness(&self, toolchain: &Toolchain, model: &AgentModel) -> Readiness {
        let mut readiness = Readiness::default();
        if self.routes.architecture_catalogs.is_empty() {
            readiness
                .discovery
                .push("The bundle has no capability catalog".into());
        }
        if self.routes.knowledge_corpora.is_empty() && self.routes.db.is_none() {
            readiness
                .assembly
                .push("The bundle has no knowledge corpus".into());
        }
        if self.routes.foundations.is_none() {
            readiness
                .assembly
                .push("The bundle has no project foundation".into());
        }
        if self.routes.asset_roots.is_empty() {
            readiness
                .assembly
                .push("The bundle has no SDK sources".into());
        }
        let ninja = executable("ninja");
        for (missing, message) in [
            (
                !toolchain.cmake.as_deref().is_some_and(Path::is_file),
                "Select the CMake executable",
            ),
            (
                !toolchain
                    .compiler_bin
                    .as_ref()
                    .is_some_and(|directory| directory.is_dir()),
                // Which compiler a target needs is the catalog's knowledge, so
                // only the folder is checked here.
                "Select the folder containing the cross compiler",
            ),
            (
                !toolchain
                    .ninja_bin
                    .as_ref()
                    .is_some_and(|directory| directory.join(&ninja).is_file()),
                "Select the folder containing ninja",
            ),
        ] {
            if missing {
                readiness.build.push(message.into());
            }
        }
        if self.listed_tool("bkpt-ai").is_none() {
            readiness
                .native_agent
                .push("The bundle has no native agent".into());
        }
        if model.provider.is_empty() || model.model.is_empty() {
            readiness
                .native_agent
                .push("Choose a provider and model for the native agent".into());
        }
        readiness
    }
}

/// A verification that already succeeded for exactly these file sizes and
/// times. Stored beside the generated configuration.
pub fn verified_before(runtime_directory: &Path, fingerprint: &str) -> bool {
    fs::read_to_string(runtime_directory.join("verified"))
        .is_ok_and(|stored| stored.trim() == fingerprint)
}

pub fn record_verified(runtime_directory: &Path, fingerprint: &str) -> Result<()> {
    fs::create_dir_all(runtime_directory)?;
    fs::write(runtime_directory.join("verified"), fingerprint)
        .with_context(|| format!("Record verification in {}", runtime_directory.display()))
}

pub fn runtime_directory(data_directory: &Path, bundle: &Bundle) -> PathBuf {
    let short_hash = bundle.manifest_sha256.get(..12).unwrap_or_default();
    data_directory.join(format!("{}-{short_hash}", bundle.id))
}

/// A developer's own tools and route configuration, used as given. Nothing is
/// verified, so the interface must label it as a development setup.
pub fn explicit_runtime(
    firmware_tool: &Path,
    firmware_config: &Path,
    agent_tool: Option<&Path>,
    agent_config: Option<&Path>,
    plugin_directory: Option<&Path>,
) -> Result<Runtime> {
    for path in [Some(firmware_tool), Some(firmware_config), agent_tool, agent_config]
        .into_iter()
        .flatten()
    {
        if !path.is_absolute() {
            bail!("Use absolute paths: {}", path.display());
        }
        ensure!(path.is_file(), "File not found: {}", path.display());
    }
    Ok(Runtime {
        directory: firmware_config
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        firmware_tool: firmware_tool.to_path_buf(),
        firmware_config: firmware_config.to_path_buf(),
        agent_tool: agent_tool.map(Path::to_path_buf),
        agent_config: agent_config.map(Path::to_path_buf),
        plugin_directory: plugin_directory
            .filter(|directory| directory.is_dir())
            .map(Path::to_path_buf),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn fixture(root: &Path) -> Vec<(String, Vec<u8>)> {
        let tool = format!("bin/{}", executable("bkpt-fw"));
        let agent = format!("bin/{}", executable("bkpt-ai"));
        let routes = json!({
            "schema": 1,
            "db": "catalogs/chip.sqlite",
            "foundations": "foundations/index.json",
            "asset_roots": {"sdk": "assets/sdk"},
            "knowledge_corpora": {"chip": "catalogs/chip.sqlite"},
            "architecture_catalogs": {"chip-capabilities": "catalogs/graph.sqlite"},
        });
        let files: Vec<(String, Vec<u8>)> = vec![
            (ROUTES.into(), serde_json::to_vec(&routes).unwrap_or_default()),
            (tool, b"tool".to_vec()),
            (agent, b"agent".to_vec()),
            ("catalogs/chip.sqlite".into(), b"corpus".to_vec()),
            ("catalogs/graph.sqlite".into(), b"graph".to_vec()),
            ("foundations/index.json".into(), b"{}".to_vec()),
            ("assets/sdk/driver.c".into(), b"int x;".to_vec()),
            (
                "claude-code/.claude-plugin/plugin.json".into(),
                b"{}".to_vec(),
            ),
        ];
        for (path, bytes) in &files {
            let target = root.join(path);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).expect("create fixture directory");
            }
            fs::write(target, bytes).expect("write fixture file");
        }
        let inventory: Vec<Value> = files
            .iter()
            .map(|(path, bytes)| json!({"path": path, "sha256": hash(bytes), "bytes": bytes.len()}))
            .collect();
        fs::write(
            root.join(MANIFEST),
            serde_json::to_vec(&json!({"schema": 1, "id": "fixture-bundle", "files": inventory}))
                .expect("encode manifest"),
        )
        .expect("write manifest");
        files
    }

    #[test]
    fn verified_bundle_resolves_absolute_configuration_outside_itself() {
        let root = tempfile::tempdir().expect("bundle directory");
        let data = tempfile::tempdir().expect("data directory");
        fixture(root.path());
        let bundle = Bundle::open(root.path()).expect("open bundle");
        bundle
            .verify(&AtomicBool::new(false))
            .expect("fixture verifies");
        let model = AgentModel {
            provider: "anthropic".into(),
            model: "model".into(),
        };
        let runtime = bundle
            .write_runtime(data.path(), &Toolchain::default(), &model, false)
            .expect("write runtime");
        assert!(runtime.firmware_config.starts_with(data.path()));
        assert!(!root.path().join("runtime").exists());
        let config: Value = serde_json::from_slice(
            &fs::read(&runtime.firmware_config).expect("read firmware config"),
        )
        .expect("parse firmware config");
        let catalog = config["architecture_catalogs"]["chip-capabilities"]
            .as_str()
            .expect("catalog path");
        assert!(Path::new(catalog).is_absolute() && Path::new(catalog).is_file());
        let agent: Value = serde_json::from_slice(
            &fs::read(runtime.agent_config.as_ref().expect("agent config"))
                .expect("read agent config"),
        )
        .expect("parse agent config");
        assert_eq!(agent["workflow"], "embedded");
        assert_eq!(agent["model"], "model");
        assert_eq!(agent["corpora"][0]["id"], "chip");
        assert!(runtime.plugin_directory.is_some());
        // A second bundle location gets its own configuration, so moving a bundle cannot leave stale paths behind.
        let fingerprint = bundle.stat_fingerprint().expect("fingerprint");
        assert!(!verified_before(&runtime.directory, &fingerprint));
        record_verified(&runtime.directory, &fingerprint).expect("record");
        assert!(verified_before(&runtime.directory, &fingerprint));
    }

    #[test]
    fn an_unranked_write_keeps_the_cmake_a_ranked_write_chose() {
        let root = tempfile::tempdir().expect("bundle directory");
        let data = tempfile::tempdir().expect("data directory");
        let tools = tempfile::tempdir().expect("tools directory");
        fixture(root.path());
        let bundle = Bundle::open(root.path()).expect("open bundle");
        let (newest, first) = (tools.path().join("cmake-new"), tools.path().join("cmake-first"));
        fs::write(&newest, b"").expect("cmake");
        fs::write(&first, b"").expect("cmake");
        let with = |cmake: &Path| Toolchain { cmake: Some(cmake.to_path_buf()), ..Toolchain::default() };
        let written = |runtime: &Runtime| -> Value {
            serde_json::from_slice(&fs::read(runtime.agent_config.as_ref().expect("agent config")).expect("read"))
                .expect("parse")
        };
        let model = AgentModel::default();
        let ranked = bundle.write_runtime(data.path(), &with(&newest), &model, false).expect("ranked write");
        assert_eq!(written(&ranked)["firmware_cmake"], json!(newest));
        let kept = bundle.write_runtime(data.path(), &with(&first), &model, true).expect("unranked write");
        assert_eq!(written(&kept)["firmware_cmake"], json!(newest), "a catalog read does not replace the ranked CMake");
        let replaced = bundle.write_runtime(data.path(), &with(&first), &model, false).expect("ranked write");
        assert_eq!(written(&replaced)["firmware_cmake"], json!(first));
    }

    #[test]
    fn changed_missing_unlisted_and_unsafe_files_are_rejected() {
        let cancelled = AtomicBool::new(false);
        let root = tempfile::tempdir().expect("bundle directory");
        fixture(root.path());
        fs::write(root.path().join("catalogs/graph.sqlite"), b"other").expect("corrupt");
        let error = Bundle::open(root.path())
            .expect("open")
            .verify(&cancelled)
            .expect_err("corruption is detected");
        assert!(error.to_string().contains("catalogs/graph.sqlite"));

        let root = tempfile::tempdir().expect("bundle directory");
        fixture(root.path());
        fs::write(root.path().join("bin/extra.dll"), b"x").expect("add file");
        let error = Bundle::open(root.path())
            .expect("open")
            .verify(&cancelled)
            .expect_err("unlisted file is detected");
        assert!(error.to_string().contains("Unlisted"));

        let root = tempfile::tempdir().expect("bundle directory");
        fixture(root.path());
        fs::remove_file(root.path().join("foundations/index.json")).expect("remove");
        assert!(
            Bundle::open(root.path())
                .expect("open")
                .verify(&cancelled)
                .is_err()
        );

        for unsafe_path in ["../outside", "/absolute", "C:/drive", "a//b", "a/./b"] {
            assert!(normalized(unsafe_path).is_err(), "{unsafe_path}");
        }
        assert_eq!(normalized("a\\b/c").expect("mixed separators"), "a/b/c");
    }

    #[test]
    fn readiness_names_what_each_step_still_needs() {
        let root = tempfile::tempdir().expect("bundle directory");
        fixture(root.path());
        let bundle = Bundle::open(root.path()).expect("open");
        let readiness = bundle.readiness(&Toolchain::default(), &AgentModel::default());
        assert!(readiness.discovery.is_empty() && readiness.assembly.is_empty());
        assert_eq!(readiness.build.len(), 3);
        assert_eq!(readiness.native_agent.len(), 1);
        assert!(
            explicit_runtime(Path::new("relative"), Path::new("relative"), None, None, None)
                .is_err()
        );
    }
}
