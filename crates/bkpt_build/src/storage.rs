// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{
    BuildProject, LocalBindings,
    settings::{self, SettingsDocument},
};
use anyhow::{Context as _, Result, ensure};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct FileSnapshot {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl FileSnapshot {
    pub fn read(path: PathBuf) -> Result<Self> {
        let bytes = read_optional(&path)?;
        Ok(Self { path, bytes })
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        self.bytes.as_deref()
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn document(&self) -> Result<SettingsDocument> {
        SettingsDocument::from_bytes(self.bytes().filter(|bytes| !bytes.is_empty()).unwrap_or(b"{}"))
            .with_context(|| format!("Cannot load {}", self.path.display()))
    }
}

fn only_preferences_changed(original: &FileSnapshot, next: &FileSnapshot) -> Result<bool> {
    type Settings = serde_json::Map<String, Value>;
    let mut before: Settings = serde_json::from_slice(original.bytes().filter(|bytes| !bytes.is_empty()).unwrap_or(b"{}"))?;
    let mut after: Settings = serde_json::from_slice(next.bytes().filter(|bytes| !bytes.is_empty()).unwrap_or(b"{}"))?;
    let debug_changed = before.remove("debug") != after.remove("debug");
    if before == after {
        return Ok(debug_changed);
    }

    fn take_graph(settings: &mut Settings) -> Option<Value> {
        let system = settings.get_mut("system")?.as_object_mut()?;
        let graph = system.remove("graph");
        // The graph writer removes the section when its last key is unlinked.
        if system.is_empty() {
            settings.remove("system");
        }
        graph
    }
    let graph_changed = take_graph(&mut before) != take_graph(&mut after);
    Ok(graph_changed && before == after)
}

#[derive(Clone, Debug)]
pub struct WorkspaceSettings {
    root: PathBuf,
    pub file: FileSnapshot,
    pub resolved: std::result::Result<settings::ResolvedSettings, String>,
}

impl WorkspaceSettings {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn verify_unchanged(&self) -> Result<()> {
        ensure!(read_optional(&self.file.path)? == self.file.bytes,
            "Settings changed on disk: {}. Reload before saving.", self.file.path.display());
        Ok(())
    }

    /// Rebase a build draft only across independent debug or graph saves.
    pub fn refresh_debug_changes(&self) -> Result<Self> {
        let current = Self::load(&self.root)?;
        ensure!(self.file.bytes == current.file.bytes || only_preferences_changed(&self.file, &current.file)?,
            "Settings changed on disk at {}. Reload before building.", self.file.path.display());
        Ok(current)
    }

    fn from_snapshot(root: PathBuf, file: FileSnapshot) -> Self {
        let resolved = file.document().and_then(|document| document.resolve())
            .map_err(|error| format!("{error:#}"));
        Self { root, file, resolved }
    }

    /// Inspection never creates the project directory or a lock.
    pub fn load(root: &Path) -> Result<Self> {
        let root = root.canonicalize().context("Cannot open project directory")?;
        ensure!(root.is_dir(), "Choose a project directory");
        let file = FileSnapshot::read(settings::path(&root))?;
        Ok(Self::from_snapshot(root, file))
    }

    pub fn ready(&self) -> bool {
        self.resolved.as_ref().is_ok_and(|settings| {
            settings.project.is_some() && settings.local.valid().is_some()
        })
    }

    pub fn reset_setup(&self) -> Result<()> {
        let _build = crate::hooks::ProjectLease::acquire(&self.root)?;
        let lease = SettingsLease::acquire(&self.root)?;
        self.verify_unchanged()?;
        let Some(bytes) = self.file.bytes().filter(|bytes| !bytes.is_empty()) else { return Ok(()) };
        let mut settings: serde_json::Map<String, Value> = serde_json::from_slice(bytes)?;
        let mut changed = false;
        for (section, keys) in [("build", &["project", "local"][..]), ("debug", &["session", "sessionLocal", "tools"][..])] {
            if let Some(fields) = settings.get_mut(section).and_then(Value::as_object_mut) {
                for &key in keys {
                    changed |= fields.remove(key).is_some();
                }
                if fields.is_empty() { settings.remove(section); }
            }
        }
        if !changed { return Ok(()); }
        let mut bytes = serde_json::to_vec_pretty(&settings)?;
        bytes.push(b'\n');
        lease.replace(&self.file, &bytes)?;
        Ok(())
    }

    pub fn save_build(
        &self,
        project: &BuildProject,
        local: &LocalBindings,
        reviewed: Option<&Value>,
    ) -> Result<FileSnapshot> {
        let bytes = self.file.document()?.with_build(project, local, reviewed)?;
        let lease = SettingsLease::acquire(&self.root)?;
        lease.replace(&self.file, &bytes)
    }

    pub(crate) fn accept_written(&mut self, snapshot: FileSnapshot) {
        *self = Self::from_snapshot(self.root.clone(), snapshot);
    }
}

/// All BKPT settings writers use this same advisory lock. Editors that ignore it
/// are covered by optimistic byte checks, not an OS compare-and-swap guarantee.
pub struct SettingsLease {
    _file: File,
    root: PathBuf,
}

impl SettingsLease {
    pub fn acquire(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        let directory = root.join(".bkpt");
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("Cannot create BKPT settings directory"),
        }
        ensure_regular(&directory, true)?;
        let path = directory.join("settings.lock");
        if path.exists() {
            ensure_regular(&path, false)?;
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        no_follow(&mut options);
        let file = options.open(&path)?;
        check_file(&file, &path)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => {
                    return Err(error).context(
                        "Another BKPT window is saving settings; retry after it finishes",
                    );
                }
            }
        }
        Ok(Self { _file: file, root })
    }
}

impl SettingsLease {
    pub fn preflight(&self, snapshot: &FileSnapshot, bytes: &[u8]) -> Result<()> {
        let root = &self.root;
        let path = &snapshot.path;
        ensure!(
            bytes.len() <= settings::MAX_SETTINGS_BYTES,
            "Settings exceed 1 MiB"
        );
        ensure!(
            path.parent() == Some(root.join(".bkpt").as_path()),
            "Only native BKPT settings can be saved"
        );
        ensure!(
            path.file_name().and_then(|name| name.to_str()) == Some(settings::FILE_NAME),
            "Unsupported settings write target"
        );
        ensure_regular(&root.join(".bkpt"), true)?;
        ensure!(
            read_optional(path)? == snapshot.bytes,
            "Settings changed on disk; reload before saving"
        );
        if let Ok(metadata) = fs::metadata(path) {
            ensure!(
                !metadata.permissions().readonly(),
                "Settings are read-only; check out or unlock the file before saving"
            );
        }
        Ok(())
    }

    /// Replace the entire document atomically under the workspace lease.
    pub fn replace(
        &self,
        snapshot: &FileSnapshot,
        bytes: &[u8],
    ) -> Result<FileSnapshot> {
        self.preflight(snapshot, bytes)?;
        let root = &self.root;
        let path = &snapshot.path;
        let mut temporary = tempfile::Builder::new()
            .prefix(".settings-")
            .tempfile_in(root.join(".bkpt"))?;
        temporary.write_all(bytes)?;
        if let Ok(metadata) = fs::metadata(path) {
            temporary
                .as_file()
                .set_permissions(metadata.permissions())?;
        }
        temporary.as_file().sync_all()?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            self.preflight(snapshot, bytes)?;
            match temporary.persist(path) {
                Ok(_) => break,
                Err(error)
                    if cfg!(windows)
                        && matches!(error.error.raw_os_error(), Some(5 | 32 | 33))
                        && Instant::now() < deadline =>
                {
                    temporary = error.file;
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => return Err(error.error).context("Cannot replace settings file"),
            }
        }
        #[cfg(unix)]
        File::open(root.join(".bkpt"))?.sync_all()?;
        Ok(FileSnapshot {
            path: path.clone(),
            bytes: Some(bytes.to_vec()),
        })
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    let directory = path.parent().context("Missing settings directory")?;
    match fs::symlink_metadata(directory) {
        Ok(_) => ensure_regular(directory, true)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("Cannot inspect {}", directory.display())),
    }
    match fs::symlink_metadata(path) {
        Ok(_) => ensure_regular(path, false)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot inspect {}", path.display()));
        }
    }
    let mut options = OpenOptions::new();
    options.read(true);
    no_follow(&mut options);
    let file = options
        .open(path)
        .with_context(|| format!("Cannot read {}", path.display()))?;
    check_file(&file, path)?;
    let mut bytes = Vec::new();
    file.take(settings::MAX_SETTINGS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= settings::MAX_SETTINGS_BYTES,
        "{} exceeds 1 MiB",
        path.display()
    );
    Ok(Some(bytes))
}

fn ensure_regular(path: &Path, directory: bool) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        !metadata.file_type().is_symlink(),
        "BKPT settings cannot use symbolic links: {}",
        path.display()
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            metadata.file_attributes() & 0x400 == 0,
            "BKPT settings cannot use reparse points: {}",
            path.display()
        );
    }
    ensure!(
        if directory {
            metadata.is_dir()
        } else {
            metadata.is_file()
        },
        "Unexpected settings file type: {}",
        path.display()
    );
    Ok(())
}

fn no_follow(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000);
    }
}

// ntfs-3g counts a Windows short name as a second link. Require the driver's
// alias on the open file and verify the sibling without following symlinks.
#[cfg(target_os = "linux")]
pub(crate) fn has_ntfs_short_name(file: &File, path: &Path, metadata: &fs::Metadata) -> bool {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

    const FUSE: rustix::fs::FsWord = libc::FUSE_SUPER_MAGIC as _;
    if !rustix::fs::fstatfs(file).is_ok_and(|fs| fs.f_type == FUSE) {
        return false;
    }
    // ntfs-3g returns EMLINK for multiple independent names, including when
    // one was created as a combined Windows/DOS name. Never guess on error.
    let mut buffer = [0; 48];
    let Ok(len) = rustix::fs::fgetxattr(file, "system.ntfs_dos_name", &mut buffer[..]) else {
        return false;
    };
    let Some(bytes) = buffer.get(..len) else { return false };
    let alias = std::ffi::OsStr::from_bytes(bytes);
    if Path::new(alias).file_name() != Some(alias)
        || path.file_name().is_none_or(|name| name.eq_ignore_ascii_case(alias))
    {
        return false;
    }
    fs::symlink_metadata(path.with_file_name(alias)).is_ok_and(|short| {
        short.is_file() && short.nlink() == 2
            && short.dev() == metadata.dev() && short.ino() == metadata.ino()
    })
}

fn check_file(file: &File, path: &Path) -> Result<()> {
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "Expected a regular settings file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            #[cfg(target_os = "linux")]
            if metadata.nlink() == 2 && has_ntfs_short_name(file, path, &metadata) {
                return Ok(());
            }
            anyhow::bail!("Settings cannot use hard links: {}", path.display());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        ensure!(
            metadata.file_attributes() & 0x400 == 0,
            "Settings cannot use reparse points"
        );
        let mut information: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        ensure!(
            unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut information) } != 0,
            "Cannot inspect settings file links"
        );
        ensure!(
            information.nNumberOfLinks == 1,
            "Settings cannot use hard links: {}", path.display()
        );
    }
    Ok(())
}
