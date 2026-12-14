// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, ensure};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub entries: usize,
    pub bytes: u64,
    pub file_bytes: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            entries: 100_000,
            bytes: 2 * 1024 * 1024 * 1024,
            file_bytes: 256 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub fingerprint: Option<String>,
    pub bytes: u64,
    pub mode: u32,
    #[serde(skip)]
    modified: Option<std::time::SystemTime>,
}

#[derive(Clone, Debug)]
pub struct Manifest {
    root: PathBuf,
    entries: BTreeMap<String, Entry>,
    excluded: BTreeSet<String>,
    limits: Limits,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub enum MetadataPolicy {
    FilesOnly,
    Eclipse,
}

#[derive(Debug)]
pub struct Stage {
    pub directory: PathBuf,
    pub tree: PathBuf,
    pub workspace: PathBuf,
    original: Manifest,
    pub policy: MetadataPolicy,
    pub lock_path: PathBuf,
    manifest_digest: String,
    _lock: File,
}

#[derive(Debug, Serialize)]
pub struct Change {
    pub path: String,
    pub before: Option<Entry>,
    pub after: Option<Entry>,
}

#[derive(Debug, Serialize)]
pub struct Changes {
    pub files: Vec<Change>,
    pub complete: bool,
    pub issues: Vec<String>,
}

fn same_content(left: &Entry, right: &Entry) -> bool {
    left.fingerprint == right.fingerprint && left.bytes == right.bytes && left.mode == right.mode
}
fn same_tree(left: &BTreeMap<String, Entry>, right: &BTreeMap<String, Entry>) -> bool {
    left.len() == right.len()
        && left.iter().all(|(name, entry)| {
            right
                .get(name)
                .is_some_and(|other| same_content(entry, other))
        })
}
fn path_key(value: &str) -> String {
    if cfg!(windows) || cfg!(target_os = "macos") {
        value.to_lowercase()
    } else {
        value.to_owned()
    }
}

impl Manifest {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn verify_file(&self, name: &str, cancelled: &AtomicBool) -> Result<PathBuf> {
        let expected = self
            .entries
            .get(name)
            .context("Source is not in the built file manifest")?;
        ensure!(
            expected.fingerprint.is_some(),
            "Expected a built source file"
        );
        let path = self.root.join(name);
        let actual = transfer(&path, None, self.limits.file_bytes, cancelled)?;
        ensure!(
            same_content(expected, &actual),
            "Source differs from the built image: {}",
            path.display()
        );
        Ok(path)
    }

    pub fn entries(&self) -> &BTreeMap<String, Entry> {
        &self.entries
    }
    pub fn read(
        root: &Path,
        excluded: &[String],
        limits: Limits,
        cancelled: &AtomicBool,
    ) -> Result<Self> {
        ensure!(
            limits.entries > 0
                && limits.entries <= 100_000
                && limits.bytes <= 2 * 1024 * 1024 * 1024
                && limits.file_bytes <= 256 * 1024 * 1024,
            "Invalid staging limits"
        );
        let root = root.canonicalize()?;
        directory(&root)?;
        let mut excluded_set = BTreeSet::new();
        for path in excluded {
            relative(path)?;
            excluded_set.insert(path_key(path));
        }
        excluded_set.extend([".bkpt".into(), ".metadata".into()]);
        let mut result = Self {
            root: root.clone(),
            entries: BTreeMap::new(),
            excluded: excluded_set,
            limits,
        };
        let mut pending = vec![(root, 0usize)];
        let mut bytes = 0u64;
        let mut path_bytes = 0usize;
        let mut seen = 0usize;
        while let Some((parent, depth)) = pending.pop() {
            ensure!(!cancelled.load(Ordering::Acquire), "Staging cancelled");
            ensure!(depth < 64, "Source closure exceeds staging depth limit");
            directory(&parent)?;
            for entry in fs::read_dir(&parent)? {
                seen += 1;
                ensure!(
                    seen <= limits.entries,
                    "Source closure exceeds staging entry limit"
                );
                let path = entry?.path();
                let name = path
                    .strip_prefix(&result.root)?
                    .to_str()
                    .context("Source paths must be UTF-8")?
                    .replace(std::path::MAIN_SEPARATOR, "/");
                if path.file_name().is_some_and(|name| {
                    [".git", ".bkpt", ".metadata"]
                        .iter()
                        .any(|skip| path_key(&name.to_string_lossy()) == *skip)
                }) || result.excluded.iter().any(|excluded| {
                    path_key(&name) == *excluded
                        || path_key(&name).starts_with(&format!("{excluded}/"))
                }) {
                    continue;
                }
                relative(&name)?;
                path_bytes += name.len();
                ensure!(
                    path_bytes <= 8 * 1024 * 1024,
                    "Source closure paths exceed 8 MiB"
                );
                let metadata = unlinked(&path)?;
                if metadata.is_dir() && crate::cmake_driver::is_owned_output_directory(&path) {
                    continue;
                }
                let mode = mode(&metadata);
                let record = if metadata.is_dir() {
                    pending.push((path, depth + 1));
                    Entry {
                        fingerprint: None,
                        bytes: 0,
                        mode,
                        modified: None,
                    }
                } else {
                    ensure!(
                        metadata.is_file(),
                        "Only regular files can be staged: {name}"
                    );
                    let entry = transfer(&path, None, limits.file_bytes, cancelled)?;
                    bytes = bytes
                        .checked_add(entry.bytes)
                        .context("Staging byte overflow")?;
                    ensure!(
                        bytes <= limits.bytes,
                        "Source closure exceeds staging byte limit"
                    );
                    entry
                };
                result.entries.insert(name, record);
            }
        }
        Ok(result)
    }

    pub fn verify(&self, cancelled: &AtomicBool) -> Result<()> {
        let current = Self::read(
            &self.root,
            &self.excluded.iter().cloned().collect::<Vec<_>>(),
            self.limits,
            cancelled,
        )?;
        ensure!(
            current.entries == self.entries,
            "Original source closure changed; build again from the current project"
        );
        Ok(())
    }

    pub fn validate_eclipse_links(&self) -> Result<()> {
        for name in self.entries.keys().filter(|name| {
            Path::new(name)
                .file_name()
                .is_some_and(|name| name == ".project")
        }) {
            let path = self.root.join(name);
            let bytes = crate::cmake_driver::read_bounded(&path, 8 * 1024 * 1024)?;
            let fingerprint = format!("{:x}", Sha256::digest(&bytes));
            ensure!(
                self.entries[name].fingerprint.as_ref() == Some(&fingerprint),
                "Eclipse metadata changed after inspection: {name}"
            );
            let xml = crate::imports::xml(&bytes)?;
            ensure!(
                xml.descendants("location").next().is_none(),
                "Absolute Eclipse linked resources cannot be isolated: {name}"
            );
            for link in xml.descendants("locationURI") {
                let link = link.text.trim();
                if link == "virtual:/virtual" {
                    continue;
                }
                let (variable, suffix) = link.split_once('/').unwrap_or((link, ""));
                let suffix = decode_uri(suffix)?;
                if !suffix.is_empty() {
                    relative(&suffix)?;
                }
                let levels = if variable == "PROJECT_LOC" {
                    0
                } else {
                    variable
                        .strip_prefix("PARENT-")
                        .and_then(|value| value.strip_suffix("-PROJECT_LOC"))
                        .context("Unsupported Eclipse linked-resource variable")?
                        .parse::<usize>()?
                };
                ensure!(levels <= 64, "Linked resource parent depth exceeds limit");
                let mut parent = path.parent().context("Project metadata parent")?;
                for _ in 0..levels {
                    parent = parent
                        .parent()
                        .context("Linked resource escapes source closure")?;
                }
                let target = parent.join(&suffix);
                let target = target.strip_prefix(&self.root).context("Linked resource escapes source closure; choose a root containing every dependency")?.to_str().context("Linked resource path must be UTF-8")?.replace('\\', "/");
                ensure!(
                    target.is_empty()
                        || self
                            .entries
                            .keys()
                            .any(|name| path_key(name) == path_key(&target)),
                    "Linked resource is absent or excluded from source closure: {target}"
                );
            }
        }
        Ok(())
    }
}

impl Stage {
    pub fn original(&self) -> &Manifest {
        &self.original
    }

    /// The caller supplies an unused nonce directory beneath its local cache.
    pub fn create(
        original: Manifest,
        destination: &Path,
        policy: MetadataPolicy,
        cancelled: &AtomicBool,
    ) -> Result<Self> {
        let destination = crate::cmake_driver::canonical_future(destination)?;
        let parent = destination.parent().context("Staging directory parent")?;
        let excluded_parent = parent
            .strip_prefix(&original.root)
            .ok()
            .and_then(Path::to_str)
            .map(|path| path_key(&path.replace(std::path::MAIN_SEPARATOR, "/")))
            .is_some_and(|path| {
                original
                    .excluded
                    .iter()
                    .any(|excluded| path == *excluded || path.starts_with(&format!("{excluded}/")))
            });
        ensure!(
            !original.root.starts_with(&destination)
                && (!destination.starts_with(&original.root) || excluded_parent),
            "Staging inside the project requires an explicitly excluded build folder"
        );
        directory(parent)?;
        ensure!(
            !original.root.starts_with(parent),
            "Source closure cannot live inside the staging cache"
        );
        ensure!(!cancelled.load(Ordering::Acquire), "Staging cancelled");
        let lock_path = parent.join(format!(
            ".{}.lock",
            destination
                .file_name()
                .and_then(|name| name.to_str())
                .context("Stage directory name")?
        ));
        crate::cmake_driver::regular_or_absent(&lock_path)?;
        let mut options = OpenOptions::new();
        options.write(true).create(true);
        crate::cmake_driver::no_follow(&mut options);
        let lock = options.open(&lock_path)?;
        lock.try_lock().context("Stage is in use")?;
        fs::create_dir(&destination).context(
            "Stage already exists or cannot be created; choose a new operation directory",
        )?;
        let manifest_digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&original.entries)?)
        );
        let tree = destination.join("tree");
        let workspace = destination.join("workspace");
        fs::create_dir(&tree)?;
        fs::create_dir(&workspace)?;
        let mut owner = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination.join("owner.json"))?;
        serde_json::to_writer(
            &mut owner,
            &serde_json::json!({"schemaVersion":1,"source":original.root,"stage":destination,"manifest":manifest_digest,"policy":policy,"complete":false}),
        )?;
        owner.sync_all()?;
        for (name, entry) in &original.entries {
            ensure!(!cancelled.load(Ordering::Acquire), "Staging cancelled");
            let target = tree.join(name);
            if let Some(expected) = &entry.fingerprint {
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)?;
                let source = original.root.join(name);
                let copied = transfer(
                    &source,
                    Some(&mut file),
                    original.limits.file_bytes,
                    cancelled,
                )?;
                ensure!(
                    &copied == entry && copied.fingerprint.as_ref() == Some(expected),
                    "Source changed while copying: {name}"
                );
                if let Some(modified) = entry.modified {
                    file.set_modified(modified)?;
                }
                permissions(&target, entry.mode)?;
            } else {
                fs::create_dir(&target)?;
            }
        }
        for (name, entry) in original.entries.iter().rev() {
            if entry.fingerprint.is_none() {
                permissions(&tree.join(name), entry.mode)?;
            }
        }
        original.verify(cancelled)?;
        let staged = Manifest::read(
            &tree,
            &original.excluded.iter().cloned().collect::<Vec<_>>(),
            original.limits,
            cancelled,
        )?;
        ensure!(
            same_tree(&staged.entries, &original.entries),
            "Staged source differs from the inspected closure"
        );
        if matches!(policy, MetadataPolicy::Eclipse) {
            staged.validate_eclipse_links()?;
        }
        let mut complete = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination.join("complete.json"))?;
        serde_json::to_writer(
            &mut complete,
            &serde_json::json!({"schemaVersion":1,"manifest":manifest_digest,"policy":policy}),
        )?;
        complete.sync_all()?;
        Ok(Self {
            directory: destination,
            tree,
            workspace,
            original,
            policy,
            lock_path,
            manifest_digest,
            _lock: lock,
        })
    }

    pub fn verify_original(&self, cancelled: &AtomicBool) -> Result<()> {
        let marker: serde_json::Value = serde_json::from_slice(
            &crate::cmake_driver::read_bounded(&self.directory.join("complete.json"), 4096)?,
        )?;
        ensure!(
            marker["schemaVersion"] == 1
                && marker["manifest"].as_str() == Some(&self.manifest_digest),
            "Staging completion marker changed or is missing"
        );
        self.original.verify(cancelled)
    }

    pub fn changes(&self, cancelled: &AtomicBool) -> Result<Changes> {
        let current = match Manifest::read(
            &self.tree,
            &self.original.excluded.iter().cloned().collect::<Vec<_>>(),
            self.original.limits,
            cancelled,
        ) {
            Ok(current) => current,
            Err(error) => {
                ensure!(!cancelled.load(Ordering::Acquire), "Staging cancelled");
                return Ok(Changes {
                    files: Vec::new(),
                    complete: false,
                    issues: vec![format!(
                        "Cannot fully inspect staged build output: {error:#}"
                    )],
                });
            }
        };
        let names: BTreeSet<_> = self
            .original
            .entries
            .keys()
            .chain(current.entries.keys())
            .collect();
        let files = names
            .into_iter()
            .filter_map(|name| {
                let before = self.original.entries.get(name);
                let after = current.entries.get(name);
                let same = before
                    .zip(after)
                    .is_some_and(|(before, after)| same_content(before, after));
                (!same).then(|| Change {
                    path: name.clone(),
                    before: before.cloned(),
                    after: after.cloned(),
                })
            })
            .collect();
        Ok(Changes {
            files,
            complete: true,
            issues: Vec::new(),
        })
    }
}

fn relative(path: &str) -> Result<()> {
    crate::portable_path(path)?;
    ensure!(
        !path.contains('\\')
            && path
                .split('/')
                .all(|part| !part.is_empty() && part != "." && !part.ends_with(['.', ' '])),
        "Staging paths must use normalized portable components"
    );
    Ok(())
}

fn unlinked(path: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        !metadata.file_type().is_symlink(),
        "Source symlinks must be resolved explicitly before staging: {}",
        path.display()
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            metadata.file_attributes() & 0x400 == 0,
            "Source junctions, reparse points or cloud placeholders cannot be staged: {}",
            path.display()
        );
    }
    Ok(metadata)
}

fn directory(path: &Path) -> Result<()> {
    ensure!(
        unlinked(path)?.is_dir(),
        "Expected source/staging directory"
    );
    Ok(())
}

fn mode(metadata: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o777
    }
    #[cfg(windows)]
    {
        u32::from(metadata.permissions().readonly())
    }
}

pub(crate) fn artifact_path(path: &Path) -> Result<()> {
    // Opening a leaf without following it does not protect ancestor junctions.
    for parent in path.ancestors().skip(1) {
        if parent
            .components()
            .any(|part| matches!(part, Component::Normal(_)))
        {
            directory(parent)?;
        }
    }
    ensure!(unlinked(path)?.is_file(), "Expected regular source file");
    Ok(())
}

fn transfer(
    path: &Path,
    mut destination: Option<&mut File>,
    limit: u64,
    cancelled: &AtomicBool,
) -> Result<Entry> {
    artifact_path(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    crate::cmake_driver::no_follow(&mut options);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path)?;
    let before = file.metadata()?;
    ensure!(
        before.is_file() && before.len() <= limit,
        "Source file exceeds staging limit"
    );
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65536];
    let mut total = 0u64;
    loop {
        ensure!(!cancelled.load(Ordering::Acquire), "Staging cancelled");
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        ensure!(total <= before.len(), "Source changed while copying");
        digest.update(&buffer[..count]);
        if let Some(destination) = &mut destination {
            destination.write_all(&buffer[..count])?;
        }
    }
    let after = file.metadata()?;
    ensure!(
        total == before.len()
            && before.len() == after.len()
            && before.modified()? == after.modified()?
            && mode(&before) == mode(&after),
        "Source changed while copying"
    );
    Ok(Entry {
        fingerprint: Some(format!("{:x}", digest.finalize())),
        bytes: total,
        mode: mode(&before),
        modified: Some(before.modified()?),
    })
}

pub(crate) fn artifact_fingerprint(path: &Path) -> Result<String> {
    let entry = transfer(path, None, 1024 * 1024 * 1024, &AtomicBool::new(false))?;
    ensure!(entry.bytes > 0, "Built image is empty");
    entry.fingerprint.context("Image fingerprint is missing")
}

fn permissions(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))?;
    }
    #[cfg(windows)]
    {
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_readonly(mode != 0);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn decode_uri(value: &str) -> Result<String> {
    let mut result = Vec::new();
    let mut remaining = value.as_bytes();
    while let Some((&first, tail)) = remaining.split_first() {
        if first == b'%' {
            ensure!(
                tail.len() >= 2,
                "Invalid percent escape in Eclipse linked resource"
            );
            let digit = |value: u8| {
                (value as char)
                    .to_digit(16)
                    .context("Invalid percent escape in Eclipse linked resource")
            };
            result.push((digit(tail[0])? * 16 + digit(tail[1])?) as u8);
            remaining = &tail[2..];
        } else {
            result.push(first);
            remaining = tail;
        }
    }
    String::from_utf8(result).context("Linked resource URI must be UTF-8")
}
