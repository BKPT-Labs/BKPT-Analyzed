// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{
    BuildProject, Image, ImageKey,
    receipt::{self, BuiltArtifact},
    service::{ProjectOutcome, UnitReport},
    stage::Stage,
};
use anyhow::{Context as _, Result, ensure};
use object::Object as _;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

const IMAGE_LIMIT: usize = 64 * 1024 * 1024;
pub const SET_LIMIT: usize = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageArchitecture {
    Arm32,
    Arm64,
    Riscv32,
    Riscv64,
    X86,
    X86_64,
    Other,
}
impl ImageArchitecture {
    fn from_object(value: object::Architecture) -> Self {
        match value {
            object::Architecture::Arm => Self::Arm32,
            object::Architecture::Aarch64 => Self::Arm64,
            object::Architecture::Riscv32 => Self::Riscv32,
            object::Architecture::Riscv64 => Self::Riscv64,
            object::Architecture::I386 => Self::X86,
            object::Architecture::X86_64 => Self::X86_64,
            _ => Self::Other,
        }
    }
    fn compatible(self, family: &str) -> bool {
        match family.to_ascii_lowercase().as_str() {
            "arm" => matches!(self, Self::Arm32 | Self::Arm64),
            "riscv" => matches!(self, Self::Riscv32 | Self::Riscv64),
            "x86" => matches!(self, Self::X86 | Self::X86_64),
            // Catalog-defined future architectures remain data. The runtime's
            // capability check decides whether that target can be debugged.
            _ => true,
        }
    }
}

#[derive(Debug)]
pub struct FrozenImage {
    pub image: Image,
    pub path: PathBuf,
    pub source_path: PathBuf,
    pub fingerprint: String,
    pub bytes: u64,
    pub architecture: ImageArchitecture,
}

#[derive(Debug)]
pub struct PreparedImages {
    configuration: String,
    root: PathBuf,
    images: BTreeMap<ImageKey, FrozenImage>,
    receipts: Vec<BuiltArtifact>,
    stages: BTreeMap<String, Arc<Stage>>,
    image_stages: BTreeMap<ImageKey, String>,
    source_names: BTreeMap<String, BTreeMap<String, String>>,
    // Handles precede the directory so Windows releases sharing restrictions
    // before tempfile removes the owned files.
    _handles: Vec<File>,
    directory: PathBuf,
    cleanup: Option<tempfile::TempDir>,
}

impl PreparedImages {
    pub fn prepare(
        project: &BuildProject,
        outcome: &ProjectOutcome,
        required: &[ImageKey],
        cache: &Path,
        cancelled: &AtomicBool,
    ) -> Result<Self> {
        Self::prepare_images(project, outcome, required, Some(cache), cancelled)
    }

    /// Studio hands the checked build outputs directly to the selected tool.
    pub fn from_outputs(
        project: &BuildProject,
        outcome: &ProjectOutcome,
        required: &[ImageKey],
        cancelled: &AtomicBool,
    ) -> Result<Self> {
        Self::prepare_images(project, outcome, required, None, cancelled)
    }

    fn prepare_images(
        project: &BuildProject,
        outcome: &ProjectOutcome,
        required: &[ImageKey],
        cache: Option<&Path>,
        cancelled: &AtomicBool,
    ) -> Result<Self> {
        receipt::cancelled(cancelled)?;
        ensure!(
            outcome.failure.is_none(),
            "The complete image build must succeed before preparing a launch"
        );
        let plan = project.plan_images(&outcome.configuration, required)?;
        let mut artifacts = Vec::new();
        let mut images = Vec::new();
        let mut stages = BTreeMap::new();
        let mut image_stages = BTreeMap::new();
        for binding in &plan.images {
            let unit = outcome
                .units
                .get(&binding.unit)
                .context("A required build unit did not complete")?;
            ensure!(
                unit.warnings.is_empty(),
                "Resolve build warnings before preparing images: {}",
                unit.warnings.iter().take(8).cloned().collect::<Vec<_>>().join("; ")
            );
            let artifact = unit.artifacts.get(&binding.artifact).with_context(|| {
                format!(
                    "Build {} / {} before preparing a launch",
                    binding.image.core_role, binding.image.image_id
                )
            })?;
            ensure!(
                !artifact.auxiliary,
                "A hook side output cannot replace a mapped image implicitly"
            );
            let image = project
                .images
                .iter()
                .find(|image| image.key == binding.image)
                .context("Image identity is missing")?;
            artifacts.push(artifact);
            images.push(image);
            if let UnitReport::External { stage, .. } = &unit.report {
                image_stages.insert(binding.image.clone(), binding.unit.clone());
                stages.insert(
                    binding.unit.clone(),
                    stage
                        .clone()
                        .context("Build the original project before preparing images")?,
                );
            }
        }
        let mut source_names = BTreeMap::new();
        let mut source_bytes = 0usize;
        let mut source_count = 0usize;
        for (unit, stage) in &stages {
            let mut names = BTreeMap::new();
            let mut ambiguous = BTreeSet::new();
            for (name, entry) in stage.original().entries() {
                receipt::cancelled(cancelled)?;
                if entry.fingerprint.is_some() {
                    let key = path_key(Path::new(name));
                    source_bytes += key.len() + name.len();
                    source_count += 1;
                    ensure!(
                        source_bytes <= 16 * 1024 * 1024 && source_count <= 200_000,
                        "Launch source mappings exceed their storage limit"
                    );
                    if names.insert(key.clone(), name.clone()).is_some() {
                        ambiguous.insert(key);
                    }
                }
            }
            names.retain(|key, _| !ambiguous.contains(key));
            source_names.insert(unit.clone(), names);
        }
        let settings = artifacts
            .first()
            .and_then(|artifact| artifact.settings.as_ref())
            .context(
                "Image set has no saved project provenance; build through the project workflow",
            )?;
        ensure!(
            settings
                .resolved
                .as_ref()
                .ok()
                .and_then(|resolved| resolved.project.as_ref())
                == Some(project),
            "Build project changed; build the requested images again"
        );
        for artifact in &artifacts {
            ensure!(
                artifact
                    .settings
                    .as_ref()
                    .is_some_and(|other| Arc::ptr_eq(settings, other)),
                "Images must come from one complete project build operation"
            );
            ensure!(
                fs::symlink_metadata(&artifact.path)
                    .with_context(|| format!("Cannot inspect image {}", artifact.path.display()))?
                    .len()
                    <= IMAGE_LIMIT as u64,
                "A debug image exceeds 64 MiB"
            );
        }
        let root = settings.root().canonicalize()?;
        let bytes = receipt::verify_batch(&artifacts, cancelled, SET_LIMIT)?;
        let mut architectures = Vec::new();
        for (image, bytes) in images.iter().zip(&bytes) {
            ensure!(
                bytes.starts_with(b"\x7fELF"),
                "Debugging requires ELF images; the selected post-processed output is not ELF"
            );
            let elf = object::File::parse(bytes.as_ref()).context("Invalid debug ELF")?;
            ensure!(
                matches!(
                    elf.kind(),
                    object::ObjectKind::Executable | object::ObjectKind::Dynamic
                ),
                "Debugging requires a linked ELF, not a relocatable object"
            );
            let architecture = ImageArchitecture::from_object(elf.architecture());
            let processor = project
                .processors
                .iter()
                .find(|processor| processor.id == image.key.core_role)
                .context("Image processor is missing")?;
            ensure!(
                architecture.compatible(&processor.architecture),
                "ELF architecture does not match processor {} ({})",
                processor.label,
                processor.architecture
            );
            architectures.push(architecture);
        }
        let directory;
        let mut handles = Vec::new();
        directory = if let Some(cache) = cache {
            ensure!(
                cache.is_absolute(),
                "Launch cache needs an absolute machine-local directory"
            );
            let cache = crate::cmake_driver::canonical_future(cache)?;
            ensure!(
                !overlaps(&cache, &root),
                "Launch cache must be outside the project source tree"
            );
            if let Some(local) = settings
                .resolved
                .as_ref()
                .ok()
                .and_then(|resolved| resolved.local.valid())
            {
                for directory in local
                    .build_directories
                    .values()
                    .flat_map(|units| units.values())
                {
                    let directory = crate::cmake_driver::canonical_future(Path::new(directory))?;
                    ensure!(
                        !overlaps(&cache, &directory),
                        "Launch cache must be separate from build folders"
                    );
                }
            }
            crate::launch_cache::initialize()?;
            let cleaned =
                crate::launch_cache::prune(&cache, std::time::Duration::from_secs(600), cancelled)?;
            for warning in cleaned.warnings {
                log::warn!("Launch cache cleanup: {warning}");
            }
            fs::create_dir_all(&cache)?;
            let directory = tempfile::Builder::new()
                .prefix("launch-")
                .tempdir_in(&cache)?;
            let mut lock_options = OpenOptions::new();
            lock_options.read(true).write(true).create_new(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
                lock_options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
            }
            let lock = lock_options.open(directory.path().join("lease.lock"))?;
            lock.try_lock().context("Cannot reserve launch files")?;
            crate::cmake_driver::write_owned(
                &directory.path().join("owner.json"),
                &serde_json::to_vec(
                    &serde_json::json!({"schemaVersion":1,"kind":"bkpt-launch","root":root,"configuration":outcome.configuration}),
                )?,
            )?;
            handles.push(lock);
            Some(directory)
        } else {
            None
        };
        let mut frozen = BTreeMap::new();
        let mut written = BTreeMap::new();
        for (index, (((image, bytes), architecture), artifact)) in images
            .into_iter()
            .zip(bytes)
            .zip(architectures)
            .zip(&artifacts)
            .enumerate()
        {
            receipt::cancelled(cancelled)?;
            let output_key = (artifact.path.clone(), artifact.fingerprint.clone());
            let path = if let Some(path) = written.get(&output_key) {
                PathBuf::clone(path)
            } else if let Some(directory) = &directory {
                let path = directory.path().join(format!("image-{index}.elf"));
                let mut options = OpenOptions::new();
                options.read(true).write(true).create_new(true);
                crate::cmake_driver::no_follow(&mut options);
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    options.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
                }
                let mut file = options.open(&path)?;
                for chunk in bytes.chunks(65536) {
                    receipt::cancelled(cancelled)?;
                    file.write_all(chunk)?;
                }
                file.sync_all()?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(fs::Permissions::from_mode(0o400))?;
                }
                drop(file);
                let mut reader = OpenOptions::new();
                reader.read(true);
                crate::cmake_driver::no_follow(&mut reader);
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    reader.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
                }
                let file = reader.open(&path)?;
                handles.push(file);
                written.insert(output_key, path.clone());
                path
            } else {
                artifact.path.clone()
            };
            frozen.insert(
                image.key.clone(),
                FrozenImage {
                    image: image.clone(),
                    path,
                    source_path: artifact.path.clone(),
                    fingerprint: artifact.fingerprint.clone(),
                    bytes: bytes.len() as u64,
                    architecture,
                },
            );
        }
        let prepared = Self {
            configuration: outcome.configuration.clone(),
            root,
            images: frozen,
            receipts: artifacts.into_iter().cloned().collect(),
            stages,
            image_stages,
            source_names,
            _handles: handles,
            directory: directory.as_ref().map(|dir| dir.path().to_owned()).unwrap_or_default(),
            cleanup: directory,
        };
        if prepared.cleanup.is_none() { return Ok(prepared); }
        if let Err(error) = prepared.verify_frozen(cancelled) {
            let mut incomplete = prepared;
            incomplete._handles.clear();
            drop(incomplete.cleanup.take());
            return Err(error);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&prepared.directory, fs::Permissions::from_mode(0o500))?;
        }
        Ok(prepared)
    }

    pub fn configuration(&self) -> &str {
        &self.configuration
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn images(&self) -> &BTreeMap<ImageKey, FrozenImage> {
        &self.images
    }
    pub fn stages(&self) -> &BTreeMap<String, Arc<Stage>> {
        &self.stages
    }
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Pure lookup for UI paths. Verify the returned source in the background
    /// before navigating or sending a source breakpoint to the debugger.
    pub fn editor_source(&self, compiled: &Path) -> Option<MappedSource> {
        self.stages.iter().find_map(|(unit, stage)| {
            let relative = relative_key(compiled, &stage.tree)?;
            let name = self.source_names.get(unit)?.get(&relative)?;
            Some(MappedSource::new(stage.clone(), name.clone()))
        })
    }

    pub fn compiled_source(&self, image: &ImageKey, original: &Path) -> Option<MappedSource> {
        let unit = self.image_stages.get(image)?;
        let stage = self.stages.get(unit)?;
        let relative = relative_key(original, stage.original().root())?;
        let name = self.source_names.get(unit)?.get(&relative)?;
        Some(MappedSource::new(stage.clone(), name.clone()))
    }

    /// Check the actual output paths immediately before running the tool.
    pub fn verify(&self, cancelled: &AtomicBool) -> Result<()> {
        let artifacts: Vec<_> = self.receipts.iter().collect();
        receipt::verify_hashes(&artifacts, cancelled, SET_LIMIT)?;
        if self.cleanup.is_some() { self.verify_frozen(cancelled)?; }
        Ok(())
    }

    fn verify_frozen(&self, cancelled: &AtomicBool) -> Result<()> {
        let mut seen = BTreeSet::new();
        for image in self.images.values() {
            if !seen.insert((&image.path, &image.fingerprint)) {
                continue;
            }
            let (bytes, fingerprint) = receipt::hash_image(&image.path, IMAGE_LIMIT, cancelled)?;
            ensure!(
                fingerprint == image.fingerprint && bytes as u64 == image.bytes,
                "Prepared launch image changed; prepare the build again"
            );
        }
        receipt::cancelled(cancelled)
    }
}

#[derive(Clone, Debug)]
pub struct MappedSource {
    stage: Arc<Stage>,
    name: String,
    original: PathBuf,
    compiled: PathBuf,
}
impl MappedSource {
    fn new(stage: Arc<Stage>, name: String) -> Self {
        Self {
            original: stage.original().root().join(&name),
            compiled: stage.tree.join(&name),
            stage,
            name,
        }
    }
    pub fn verify(&self, cancelled: &AtomicBool) -> Result<()> {
        self.stage.original().verify_file(&self.name, cancelled)?;
        Ok(())
    }
    pub fn original(&self) -> &Path {
        &self.original
    }
    pub fn compiled(&self) -> &Path {
        &self.compiled
    }
}

fn relative_key(path: &Path, root: &Path) -> Option<String> {
    path_key(path)
        .strip_prefix(&(path_key(root).trim_end_matches('/').to_owned() + "/"))
        .map(str::to_owned)
}

fn path_key(path: &Path) -> String {
    let value = path.to_string_lossy().replace('\\', "/");
    let value = if let Some(unc) = value.strip_prefix("//?/UNC/") {
        format!("//{unc}")
    } else {
        value.strip_prefix("//?/").unwrap_or(&value).to_owned()
    };
    let mut parts = Vec::new();
    for part in value.split('/') {
        match part {
            "." => {}
            ".." if parts.last().is_some_and(|part| !matches!(*part, "" | "..")) => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let result = parts.join("/");
    if cfg!(windows) || cfg!(target_os = "macos") {
        result.to_lowercase()
    } else {
        result
    }
}

fn overlaps(left: &Path, right: &Path) -> bool {
    path_key(left) == path_key(right)
        || relative_key(left, right).is_some()
        || relative_key(right, left).is_some()
}

impl Drop for PreparedImages {
    fn drop(&mut self) {
        if let Some(directory) = self.cleanup.take() {
            crate::launch_cache::release(directory, std::mem::take(&mut self._handles));
        }
    }
}
