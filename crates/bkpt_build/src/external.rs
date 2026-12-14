// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{
    Provider,
    cmake_driver::{self, Operation},
    execution::{self, CommandSpec, OutputBuffer, RunControl},
    receipt::BuiltArtifact,
    stage::{self, Manifest, MetadataPolicy, Stage},
};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Make,
    Stm32cubeide,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Artifact {
    pub name: String,
    pub path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EclipseProject {
    pub path: String,
    pub name: String,
    pub configuration: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub kind: Kind,
    pub working_directory: String,
    pub output_directories: Vec<String>,
    pub artifacts: Vec<Artifact>,
    #[serde(default)]
    pub arguments: Vec<String>,
    #[serde(default)]
    pub path_tools: Vec<String>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    #[serde(default)]
    pub eclipse_projects: Vec<EclipseProject>,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

fn relative(value: &str, allow_root: bool) -> Result<()> {
    if allow_root && value == "." {
        return Ok(());
    }
    crate::portable_path(value)?;
    ensure!(
        !value.contains('\\')
            && value
                .split('/')
                .all(|part| !part.is_empty() && part != "." && !part.ends_with(['.', ' '])),
        "Use a relative path with normalized forward slashes: {value}"
    );
    Ok(())
}

fn below(path: &str, directory: &str) -> bool {
    let (path, directory) = if cfg!(windows) || cfg!(target_os = "macos") {
        (path.to_lowercase(), directory.to_lowercase())
    } else {
        (path.to_owned(), directory.to_owned())
    };
    path.starts_with(&format!("{directory}/"))
}

impl Settings {
    pub fn from_provider(provider: &Provider) -> Result<Self> {
        ensure!(
            provider.id == "external-build" && provider.schema_version == 1,
            "Unsupported original-builder provider"
        );
        let settings: Self = serde_json::from_value(Value::Object(provider.settings.clone()))?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn validate(&self) -> Result<()> {
        relative(&self.working_directory, true)?;
        ensure!(
            !self.output_directories.is_empty() && self.output_directories.len() <= 128,
            "Declare between 1 and 128 generated output folders"
        );
        for path in &self.output_directories {
            relative(path, false)?;
            ensure!(
                self.working_directory != *path && !below(&self.working_directory, path),
                "The working folder cannot be inside an excluded output folder"
            );
        }
        ensure!(
            !self.artifacts.is_empty() && self.artifacts.len() <= 512,
            "Declare between 1 and 512 image outputs"
        );
        let mut names = BTreeSet::new();
        let mut paths = BTreeSet::new();
        for artifact in &self.artifacts {
            crate::text(&artifact.name, "Output name")?;
            relative(&artifact.path, false)?;
            ensure!(
                names.insert(&artifact.name) && paths.insert(artifact.path.to_lowercase()),
                "Image names and output paths must be unique"
            );
            ensure!(
                self.output_directories
                    .iter()
                    .any(|folder| below(&artifact.path, folder)),
                "Output {} must be inside a declared generated folder",
                artifact.name
            );
        }
        ensure!(
            self.arguments.len() <= 1024
                && self
                    .arguments
                    .iter()
                    .all(|argument| argument.len() <= 16384
                        && !argument.contains(['\0', '\r', '\n'])),
            "Invalid build arguments"
        );
        ensure!(
            self.path_tools.len() <= 64,
            "Choose at most 64 PATH tool bindings"
        );
        let mut tools = BTreeSet::new();
        for tool in &self.path_tools {
            ensure!(
                !tool.is_empty()
                    && tool.len() <= 128
                    && tool
                        .bytes()
                        .all(|value| value.is_ascii_alphanumeric() || matches!(value, b'_' | b'-'))
                    && tools.insert(tool),
                "PATH tool IDs must be unique portable names"
            );
        }
        ensure!(
            self.environment.len() <= 256
                && self
                    .environment
                    .iter()
                    .all(|(key, value)| !key.eq_ignore_ascii_case("PATH")
                        && !key.is_empty()
                        && !key.contains(['=', '\0'])
                        && !value.contains('\0')),
            "PATH comes from ordered tool bindings; other environment values must be valid"
        );
        ensure!(
            self.timeout_seconds
                .is_none_or(|seconds| (1..=86400).contains(&seconds)),
            "Build timeout must be 1 to 86400 seconds"
        );
        match self.kind {
            Kind::Make => ensure!(
                self.eclipse_projects.is_empty(),
                "Make routes cannot also select Eclipse configurations"
            ),
            Kind::Stm32cubeide => {
                ensure!(
                    self.arguments.is_empty(),
                    "CubeIDE arguments come from the selected projects and configurations"
                );
                ensure!(
                    !self.eclipse_projects.is_empty() && self.eclipse_projects.len() <= 64,
                    "Select between 1 and 64 Eclipse projects"
                );
                let mut projects = BTreeSet::new();
                for project in &self.eclipse_projects {
                    relative(&project.path, true)?;
                    ensure!(
                        !self
                            .output_directories
                            .iter()
                            .any(|folder| project.path == *folder || below(&project.path, folder)),
                        "An Eclipse project cannot be inside an excluded output folder"
                    );
                    for value in [&project.name, &project.configuration] {
                        crate::text(value, "Eclipse selector")?;
                        ensure!(
                            !value.contains(['/', '\\', '\n', '\r']),
                            "Eclipse names cannot contain path separators or newlines"
                        );
                    }
                    ensure!(
                        projects.insert(&project.name),
                        "Choose one configuration for each Eclipse project per build unit"
                    );
                }
            }
        }
        Ok(())
    }

    pub fn targets(&self) -> Vec<String> {
        self.artifacts
            .iter()
            .map(|artifact| artifact.name.clone())
            .collect()
    }
}

#[derive(Debug)]
pub struct Unit {
    pub source: PathBuf,
    pub build: PathBuf,
    pub executable: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub tools: BTreeMap<PathBuf, String>,
    pub identity: String,
    pub settings: Settings,
}

#[derive(Debug)]
pub struct Outcome {
    pub stage: Option<Arc<Stage>>,
    pub targets: Vec<String>,
    pub artifacts: BTreeMap<String, BuiltArtifact>,
    pub changes: stage::Changes,
    pub warnings: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct Guard {
    stage: Arc<Stage>,
    tools: BTreeMap<PathBuf, String>,
}
impl Guard {
    pub(crate) fn verify(&self, cancelled: &AtomicBool) -> Result<()> {
        self.stage.verify_original(cancelled)?;
        cmake_driver::check_inputs(&self.tools)
    }
    pub(crate) fn qualified_tools(&self, inputs: &BTreeMap<PathBuf, String>) -> bool {
        &self.tools == inputs
    }
    pub(crate) fn check_path(&self, path: &Path) -> Result<()> {
        ensure!(
            path.starts_with(&self.stage.tree),
            "Image is outside its staged build"
        );
        stage::artifact_path(path)
    }
    pub(crate) fn fingerprint(&self, path: &Path) -> Result<String> {
        ensure!(
            path.starts_with(&self.stage.tree),
            "Image is outside its staged build"
        );
        stage::artifact_fingerprint(path)
    }
}

struct Lease {
    _lock: File,
    state: PathBuf,
    identity: Value,
}
impl Lease {
    fn acquire(unit: &Unit) -> Result<Self> {
        let build = cmake_driver::canonical_future(&unit.build)?;
        ensure!(
            !unit.source.starts_with(&build)
                && (!build.starts_with(&unit.source) || unit.excludes(&build)),
            "Original-builder output must be outside source inputs or in an excluded project build folder"
        );
        fs::create_dir_all(&build)?;
        let state = build.join(".bkpt-external.json");
        cmake_driver::regular_or_absent(&state)?;
        let path = build.join(".bkpt-build.lock");
        cmake_driver::regular_or_absent(&path)?;
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        cmake_driver::no_follow(&mut options);
        let lock = options.open(&path)?;
        lock.try_lock().context("This build folder is in use")?;
        let identity = json!({"provider":"external-build","schemaVersion":1,"binding":unit.identity,"build":build});
        if state.exists() {
            let previous: Value = serde_json::from_slice(&cmake_driver::read_bounded(
                &state,
                cmake_driver::STATE_LIMIT,
            )?)?;
            ensure!(
                previous["identity"] == identity,
                "Build folder belongs to another project, configuration, unit or host; choose an empty folder"
            );
        } else {
            for entry in fs::read_dir(&build)? {
                ensure!(
                    entry?.path() == path,
                    "Choose an empty build folder; existing outputs will not be adopted"
                );
            }
        }
        let lease = Self {
            _lock: lock,
            state,
            identity,
        };
        lease.save(true, "", &unit.tools)?;
        Ok(lease)
    }
    fn save(&self, dirty: bool, operation: &str, inputs: &BTreeMap<PathBuf, String>) -> Result<()> {
        cmake_driver::write_owned(
            &self.state,
            &serde_json::to_vec(
                &json!({"identity":self.identity,"requiresConfigure":dirty,"lastSuccessfulOperation":operation,"qualification":{"inputs":inputs}}),
            )?,
        )
    }
    fn verify(&self) -> Result<()> {
        let current: Value = serde_json::from_slice(&cmake_driver::read_bounded(
            &self.state,
            cmake_driver::STATE_LIMIT,
        )?)?;
        ensure!(
            current["identity"] == self.identity && current["requiresConfigure"] == true,
            "Build ownership changed during execution"
        );
        Ok(())
    }
}

fn nonce() -> String {
    use sha2::{Digest as _, Sha256};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let identity = format!(
        "{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    format!("{:x}", Sha256::digest(identity))[..16].to_owned()
}

fn tool_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(path) = text.strip_prefix("\\\\?\\UNC\\") {
            return format!("\\\\{path}");
        }
        text.strip_prefix("\\\\?\\").unwrap_or(&text).to_owned()
    }
    #[cfg(not(windows))]
    text.into_owned()
}

impl Unit {
    pub(crate) fn excludes(&self, path: &Path) -> bool {
        path.strip_prefix(&self.source)
            .ok()
            .and_then(Path::to_str)
            .is_some_and(|path| {
                let path = path.replace(std::path::MAIN_SEPARATOR, "/");
                self.settings.output_directories.iter().any(|folder| {
                    (if cfg!(windows) || cfg!(target_os = "macos") {
                        path.eq_ignore_ascii_case(folder)
                    } else {
                        path == *folder
                    }) || below(&path, folder)
                })
            })
    }

    fn inspect(&self, operation: &Operation) -> Result<Manifest> {
        self.settings.validate()?;
        if self.settings.kind == Kind::Stm32cubeide {
            console_launcher(&self.executable)?;
        }
        cmake_driver::check_inputs(&self.tools)?;
        let manifest = Manifest::read(
            &self.source,
            &self.settings.output_directories,
            stage::Limits::default(),
            &operation.cancelled,
        )?;
        if self.settings.kind == Kind::Stm32cubeide {
            manifest.validate_eclipse_links()?;
            let recipe = crate::imports::inspect(&self.source)?;
            for project in &self.settings.eclipse_projects {
                ensure!(
                    recipe.recipes.iter().any(|recipe| recipe.kind == "eclipse"
                        && recipe.source_root == project.path
                        && recipe.name == project.name
                        && recipe
                            .configurations
                            .iter()
                            .any(|configuration| configuration.name == project.configuration
                                && configuration.route == "eclipse-managed")),
                    "Eclipse project/configuration is missing or does not use its managed builder: {}/{}",
                    project.name,
                    project.configuration
                );
            }
        }
        Ok(manifest)
    }

    pub async fn execute(
        &self,
        operation: &Operation,
        targets: Option<&[String]>,
    ) -> Result<Outcome> {
        let available = self.settings.targets();
        if let Some(targets) = targets {
            ensure!(
                targets.iter().all(|target| available.contains(target)),
                "Selected image output is not declared by this builder"
            );
        }
        operation
            .output
            .lock()
            .map_err(|_| anyhow::anyhow!("Build output unavailable"))?
            .append(
                execution::Stream::Stdout,
                b"Inspecting original source files...\n".to_vec(),
            );
        self.settings.validate()?;
        let lease = Lease::acquire(self)?;
        let manifest = self.inspect(operation)?;
        let nonce = nonce();
        let destination = self.build.join(&nonce);
        #[cfg(windows)]
        for path in manifest.entries().keys() {
            let length = tool_path(&destination.join("tree").join(path))
                .encode_utf16()
                .count();
            ensure!(
                length + 48 < 260,
                "The staged path is too long for this Windows builder: {path}. Choose a shorter staging folder, such as C:\\bkpt\\builds"
            );
        }
        #[cfg(windows)]
        for artifact in &self.settings.artifacts {
            ensure!(
                tool_path(&destination.join("tree").join(&artifact.path))
                    .encode_utf16()
                    .count()
                    < 260,
                "Image output path is too long for this Windows builder: {}. Choose a shorter staging folder",
                artifact.path
            );
        }
        if targets.is_none() {
            manifest.verify(&operation.cancelled)?;
            lease.verify()?;
            lease.save(false, &nonce, &self.tools)?;
            return Ok(Outcome {
                stage: None,
                targets: available,
                artifacts: BTreeMap::new(),
                changes: stage::Changes {
                    files: Vec::new(),
                    complete: true,
                    issues: Vec::new(),
                },
                warnings: Vec::new(),
            });
        }
        operation
            .output
            .lock()
            .map_err(|_| anyhow::anyhow!("Build output unavailable"))?
            .append(
                execution::Stream::Stdout,
                b"Copying source files into a fresh local build folder...\n".to_vec(),
            );
        let stage = Arc::new(Stage::create(
            manifest,
            &destination,
            if self.settings.kind == Kind::Stm32cubeide {
                MetadataPolicy::Eclipse
            } else {
                MetadataPolicy::FilesOnly
            },
            &operation.cancelled,
        )?);
        let mut artifacts = BTreeMap::new();
        let mut warnings = Vec::new();
        if targets.is_some() {
            let arguments = match self.settings.kind {
                Kind::Make => self.settings.arguments.clone(),
                Kind::Stm32cubeide => {
                    let mut arguments: Vec<String> = [
                        "--launcher.suppressErrors",
                        "-nosplash",
                        "-application",
                        "org.eclipse.cdt.managedbuilder.core.headlessbuild",
                        "-data",
                    ]
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                    arguments.push(tool_path(&stage.workspace));
                    arguments.extend(["-no-indexer".into(), "-printErrorMarkers".into()]);
                    for project in &self.settings.eclipse_projects {
                        arguments
                            .extend(["-import".into(), tool_path(&stage.tree.join(&project.path))]);
                    }
                    for project in &self.settings.eclipse_projects {
                        arguments.extend([
                            "-cleanBuild".into(),
                            format!("^\\Q{}\\E$/^\\Q{}\\E$", project.name, project.configuration),
                        ]);
                    }
                    arguments
                }
            };
            let capture = Arc::new(Mutex::new(OutputBuffer::new(16 * 1024 * 1024)?));
            let result = execution::run_captured(
                &operation.worker,
                CommandSpec {
                    executable: self.executable.clone(),
                    arguments,
                    directory: PathBuf::from(tool_path(
                        &stage.tree.join(&self.settings.working_directory),
                    )),
                    environment: self.environment.clone(),
                },
                RunControl {
                    cancelled: operation.cancelled.clone(),
                    output: operation.output.clone(),
                    timeout: self
                        .settings
                        .timeout_seconds
                        .map(Duration::from_secs)
                        .unwrap_or(operation.timeout),
                },
                Some(capture.clone()),
            )
            .await;
            // Even a worker/protocol failure may follow a command that already
            // touched files. Always inspect originals before propagating it.
            let originals = stage.verify_original(&AtomicBool::new(false));
            let tools = cmake_driver::check_inputs(&self.tools);
            let capture = capture
                .lock()
                .map_err(|_| anyhow::anyhow!("Build capture unavailable"))?;
            ensure!(
                capture.dropped_bytes == 0,
                "Builder output exceeded the 16 MiB qualification limit; no images are ready"
            );
            let log: Vec<_> = capture
                .chunks()
                .iter()
                .flat_map(|chunk| chunk.bytes.iter().copied())
                .collect();
            cmake_driver::write_owned(&stage.directory.join("build.log"), &log)?;
            // Verification also runs after failure: a vendor script can refer to
            // absolute original paths. A copied tree is not an operating-system sandbox.
            originals?;
            tools?;
            let result = result?;
            ensure!(
                result.succeeded(),
                "Original builder did not finish successfully: {:?}; cancelled={}, timeout={}, cleanup={:?}",
                result.status,
                result.cancelled,
                result.timed_out,
                result.cleanup
            );
            if self.settings.kind == Kind::Stm32cubeide {
                let log = String::from_utf8_lossy(&log);
                for project in &self.settings.eclipse_projects {
                    ensure!(
                        log.lines().any(|line| line.trim_end().ends_with(&format!(
                            "**** Build of configuration {} for project {} ****",
                            project.configuration, project.name
                        ))),
                        "CubeIDE did not report building the requested configuration: {}/{}",
                        project.name,
                        project.configuration
                    );
                }
            }
        }
        let changes = stage.changes(&operation.cancelled)?;
        if !changes.complete {
            warnings.extend(changes.issues.clone());
        }
        for change in &changes.files {
            let allowed = self.settings.kind == Kind::Stm32cubeide
                && self.settings.eclipse_projects.iter().any(|project| {
                    let path = if project.path == "." {
                        ".settings/language.settings.xml".into()
                    } else {
                        format!("{}/.settings/language.settings.xml", project.path)
                    };
                    (change.path == path
                        && change
                            .after
                            .as_ref()
                            .is_some_and(|entry| entry.fingerprint.is_some()))
                        || (change.path == path.trim_end_matches("/language.settings.xml")
                            && change.before.is_none()
                            && change
                                .after
                                .as_ref()
                                .is_some_and(|entry| entry.fingerprint.is_none()))
                });
            if !allowed {
                warnings.push(format!("Builder changed staged source {} outside its declared output folders; review this result before using an image", change.path));
            }
        }
        stage.verify_original(&operation.cancelled)?;
        ensure!(
            !operation.source_changed.load(Ordering::Acquire),
            "Workspace inputs changed during this operation"
        );
        cmake_driver::check_inputs(&self.tools)?;
        lease.verify()?;
        if warnings.is_empty() {
            if let Some(selected) = targets {
                let guard = Arc::new(Guard {
                    stage: stage.clone(),
                    tools: self.tools.clone(),
                });
                for artifact in &self.settings.artifacts {
                    if !selected.is_empty() && !selected.contains(&artifact.name) {
                        continue;
                    }
                    let path = stage.tree.join(&artifact.path);
                    ensure!(
                        path.canonicalize()
                            .with_context(|| format!(
                                "Builder did not produce image {} at {}",
                                artifact.name,
                                tool_path(&path)
                            ))?
                            .starts_with(&stage.tree),
                        "Image output escaped its staging folder"
                    );
                    cmake_driver::regular_or_absent(&path)?;
                    artifacts.insert(
                        artifact.name.clone(),
                        BuiltArtifact {
                            fingerprint: guard.fingerprint(&path)?,
                            path,
                            operation: nonce.clone(),
                            state: lease.state.clone(),
                            source_changed: operation.source_changed.clone(),
                            auxiliary: false,
                            settings: None,
                            guard: crate::receipt::Guard::External(guard.clone()),
                        },
                    );
                }
            }
            lease.save(false, &nonce, &self.tools)?;
        }
        Ok(Outcome {
            stage: Some(stage),
            targets: available,
            artifacts,
            changes,
            warnings,
        })
    }
}

fn console_launcher(executable: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        File::open(executable)?
            .take(128 * 1024)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.starts_with(b"MZ") && bytes.len() >= 64,
            "Choose the CubeIDE console executable stm32cubeidec.exe"
        );
        let offset = u32::from_le_bytes(bytes[60..64].try_into()?) as usize;
        let header = bytes
            .get(offset..offset.saturating_add(94))
            .context("CubeIDE executable has no readable PE header")?;
        ensure!(
            &header[..4] == b"PE\0\0",
            "CubeIDE executable has an invalid PE header"
        );
        let subsystem = u16::from_le_bytes(header[92..94].try_into()?);
        ensure!(
            subsystem == 3,
            "Choose stm32cubeidec.exe, the CubeIDE console launcher; the GUI launcher cannot report headless build results"
        );
    }
    #[cfg(not(windows))]
    ensure!(executable.is_file(), "CubeIDE executable is unavailable");
    Ok(())
}

pub fn tool_candidates(cubeide: bool) -> Vec<PathBuf> {
    let names: &[&str] = if cubeide {
        if cfg!(windows) {
            &["stm32cubeidec.exe"]
        } else {
            &["stm32cubeide", "STM32CubeIDE"]
        }
    } else if cfg!(windows) {
        &["make.exe", "mingw32-make.exe"]
    } else {
        &["make", "gmake"]
    };
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os(if cubeide { "BKPT_CUBEIDE" } else { "BKPT_MAKE" }) {
        candidates.push(path.into());
    }
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path)
            .take(128)
            .filter(|directory| directory.is_absolute())
        {
            candidates.extend(names.iter().map(|name| directory.join(name)));
        }
    }
    if cubeide {
        if let Some(directory) = std::env::var_os("STM32CUBEIDE_ROOT") {
            candidates.extend(names.iter().map(|name| Path::new(&directory).join(name)));
        }
        #[cfg(windows)]
        if let Ok(entries) = fs::read_dir("C:/ST") {
            for entry in entries.take(64).flatten() {
                candidates.push(entry.path().join("STM32CubeIDE/stm32cubeidec.exe"));
            }
        }
        #[cfg(target_os = "macos")]
        candidates.push(PathBuf::from(
            "/Applications/STM32CubeIDE.app/Contents/MacOS/STM32CubeIDE",
        ));
    } else {
        #[cfg(windows)]
        candidates.extend([
            PathBuf::from("C:/msys64/usr/bin/make.exe"),
            PathBuf::from("C:/msys64/ucrt64/bin/mingw32-make.exe"),
        ]);
    }
    candidates.retain(|path| path.is_absolute() && path.is_file());
    candidates.sort();
    candidates.dedup();
    candidates
}

pub fn prepare(
    root: &Path,
    local: &crate::LocalBindings,
    configuration: &str,
    unit: &crate::BuildUnit,
    identity: String,
) -> Result<Unit> {
    ensure!(
        unit.hooks.is_empty(),
        "Original builders currently run their own scripts; BKPT hook phases require a CMake unit"
    );
    ensure!(
        unit.tool_source.is_none(),
        "Original builders currently require explicit machine tool bindings"
    );
    let mut settings = Settings::from_provider(&unit.provider)?;
    let executable = crate::service::tool(local, configuration, &unit.id, "builder")?;
    let source = root.join(&unit.source_root).canonicalize()?;
    let directory = local
        .build_directories
        .get(configuration)
        .and_then(|units| units.get(&unit.id))
        .context("Choose a local staging folder for this build unit")?;
    let build = cmake_driver::canonical_future(Path::new(directory))?;
    ensure!(
        !source.starts_with(&build),
        "Build output folder must not contain original sources"
    );
    for directory in local
        .build_directories
        .values()
        .flat_map(|units| units.values())
    {
        cmake_driver::validate_output_directory(Path::new(directory))?;
        let directory = cmake_driver::canonical_future(Path::new(directory))?;
        if let Ok(relative) = directory.strip_prefix(&source) {
            let relative = relative
                .to_str()
                .context("Build folder must be UTF-8")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            ensure!(
                !relative.is_empty(),
                "Build output folder cannot be the source folder"
            );
            if !settings.output_directories.contains(&relative) {
                settings.output_directories.push(relative);
            }
        }
    }
    let mut environment = execution::base_environment();
    for (key, value) in &settings.environment {
        environment.retain(|existing, _| {
            if cfg!(windows) {
                !existing.eq_ignore_ascii_case(key)
            } else {
                existing != key
            }
        });
        environment.insert(key.clone(), value.clone());
    }
    let mut paths = Vec::new();
    let mut tools = BTreeMap::new();
    tools.insert(
        executable.clone(),
        cmake_driver::file_fingerprint(&executable)?,
    );
    for id in &settings.path_tools {
        let tool = crate::service::tool(local, configuration, &unit.id, id)?;
        let parent = tool.parent().context("Tool directory")?.to_owned();
        if !paths.contains(&parent) {
            paths.push(parent);
        }
        tools.insert(tool.clone(), cmake_driver::file_fingerprint(&tool)?);
    }
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        paths.push(PathBuf::from(root).join("System32"));
    }
    #[cfg(unix)]
    paths.extend([PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
    environment.insert(
        "PATH".into(),
        std::env::join_paths(paths)?.to_string_lossy().into_owned(),
    );
    Ok(Unit {
        source,
        build,
        executable,
        environment,
        tools,
        identity,
        settings,
    })
}
