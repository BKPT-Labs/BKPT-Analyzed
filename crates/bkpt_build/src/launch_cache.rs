// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, ensure};
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::{OnceLock, atomic::AtomicBool, mpsc},
    time::{Duration, SystemTime},
};

struct Released {
    directory: PathBuf,
    handles: Vec<File>,
}
static CLEANUP: OnceLock<Result<mpsc::SyncSender<Released>, String>> = OnceLock::new();

pub(crate) fn initialize() -> Result<()> {
    let result = CLEANUP.get_or_init(|| {
        let (sender, receiver) = mpsc::sync_channel::<Released>(8);
        std::thread::Builder::new()
            .name("bkpt-launch-cleanup".into())
            .spawn(move || {
                while let Ok(released) = receiver.recv() {
                    drop(released.handles);
                    if let Err(error) =
                        remove_owned(&released.directory, Duration::ZERO, &AtomicBool::new(false))
                    {
                        log::warn!("Launch files retained for later cleanup: {error:#}");
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(sender)
    });
    result
        .as_ref()
        .map(|_| ())
        .map_err(|error| anyhow::anyhow!(error.clone()))
}

pub(crate) fn release(directory: tempfile::TempDir, handles: Vec<File>) {
    // Keeping the pathname avoids TempDir's recursive deletion on a UI thread.
    // A full queue retains this owned directory for the next bounded sweep.
    let released = Released {
        directory: directory.keep(),
        handles,
    };
    match CLEANUP.get() {
        Some(Ok(sender)) => {
            if let Err(error) = sender.try_send(released) {
                log::warn!("Launch cleanup deferred: {error}");
            }
        }
        _ => log::warn!("Launch cleanup worker unavailable; files retained for the next sweep"),
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub removed: usize,
    pub retained: usize,
    pub truncated: bool,
    pub warnings: Vec<String>,
}

/// Background-only sweep of flat, marked launch directories. An active lease,
/// unknown contents, a link, or an incomplete marker prevents removal.
pub fn prune(cache: &Path, minimum_age: Duration, cancelled: &AtomicBool) -> Result<Report> {
    ensure!(
        cache.is_absolute(),
        "Launch cache needs an absolute directory"
    );
    let mut report = Report::default();
    let entries = match fs::read_dir(cache) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(report),
        Err(error) => return Err(error.into()),
    };
    for (index, entry) in entries.enumerate() {
        crate::receipt::cancelled(cancelled)?;
        if index == 1024 {
            report.truncated = true;
            break;
        }
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with("launch-") {
            continue;
        }
        match remove_owned(&entry.path(), minimum_age, cancelled) {
            Ok(true) => report.removed += 1,
            Ok(false) => report.retained += 1,
            Err(error) => {
                report.retained += 1;
                if report.warnings.len() < 16 {
                    report
                        .warnings
                        .push(format!("{}: {error:#}", entry.path().display()));
                }
            }
        }
    }
    Ok(report)
}

fn remove_owned(directory: &Path, minimum_age: Duration, cancelled: &AtomicBool) -> Result<bool> {
    crate::receipt::cancelled(cancelled)?;
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_dir() || linked(&metadata) {
        return Ok(false);
    }
    let parent = directory
        .parent()
        .context("Launch directory has no parent")?
        .canonicalize()?;
    let directory = directory.canonicalize()?;
    ensure!(
        directory.parent() == Some(parent.as_path()),
        "Launch directory escaped its cache"
    );
    let marker = directory.join("owner.json");
    if !marker.exists() {
        return Ok(false);
    }
    crate::cmake_driver::regular_or_absent(&marker)?;
    let age = SystemTime::now()
        .duration_since(fs::metadata(&marker)?.modified()?)
        .unwrap_or_default();
    if age < minimum_age {
        return Ok(false);
    }
    let owner: serde_json::Value =
        serde_json::from_slice(&crate::cmake_driver::read_bounded(&marker, 8192)?)?;
    if owner["schemaVersion"] != 1
        || owner["kind"] != "bkpt-launch"
        || !owner["root"]
            .as_str()
            .is_some_and(|root| Path::new(root).is_absolute())
        || !owner["configuration"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    {
        return Ok(false);
    }
    let lease = directory.join("lease.lock");
    crate::cmake_driver::regular_or_absent(&lease)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    crate::cmake_driver::no_follow(&mut options);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    }
    let lock = options.open(&lease)?;
    if lock.try_lock().is_err() {
        return Ok(false);
    }
    // Another sweeper may have completed while this handle was opening. It
    // removes the marker before unlocking; never enter using an earlier read.
    if !marker.exists() {
        return Ok(false);
    }
    let mut images = Vec::new();
    for entry in fs::read_dir(&directory)?.take(515) {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "lease.lock" || name == "owner.json" {
            continue;
        }
        if !name
            .strip_prefix("image-")
            .and_then(|name| name.strip_suffix(".elf"))
            .and_then(|index| index.parse::<u16>().ok())
            .is_some_and(|index| index < 512)
        {
            return Ok(false);
        }
        let metadata = entry.metadata()?;
        if !metadata.is_file() || linked(&fs::symlink_metadata(entry.path())?) {
            return Ok(false);
        }
        crate::cmake_driver::regular_or_absent(&entry.path())?;
        images.push(entry.path());
        if images.len() > 512 {
            return Ok(false);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    }
    for path in images {
        crate::receipt::cancelled(cancelled)?;
        ensure!(
            path.canonicalize()?.parent() == Some(directory.as_path()),
            "Launch file escaped its directory"
        );
        fs::remove_file(path)?;
    }
    // Removing the marker while holding the lock prevents another sweeper from
    // entering between releasing the Windows non-delete-sharing handle and unlink.
    fs::remove_file(marker)?;
    drop(lock);
    fs::remove_file(lease)?;
    fs::remove_dir(directory)?;
    Ok(true)
}

fn linked(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    false
}
