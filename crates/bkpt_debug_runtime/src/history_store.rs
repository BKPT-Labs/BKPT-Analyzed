// SPDX-License-Identifier: GPL-3.0-or-later
//! Project-local storage, with bounded scans and no traversal through links.
use crate::{HistorySession, HistoryStore};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
const MARKER: &str = "bkpt-history-session.json";
const MARKER_BYTES: &[u8] = b"{\"schema\":1,\"owner\":\"bkpt-debug-runtime\"}\n";
const LOCK: &str = ".history.lock";
const MAX_ENTRIES: usize = 100_000;

/// The file stays in place so every application locks the same OS object.
/// Cloned Arcs share ownership; the last drop releases the OS lock after a crash
/// or an orderly shutdown without relying on stale PID files.
#[derive(Debug)]
pub(crate) struct Lease {
    root: PathBuf,
    _file: fs::File,
}

pub(crate) fn acquire(project: &Path) -> Result<Arc<Lease>, String> {
    let root = safe_root(project, true)?;
    let path = root.join(LOCK);
    match fs::symlink_metadata(&path) {
        Ok(_) if !checked(&path)?.is_file() => {
            return Err("History lock is not a regular file".into())
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Do not allow the lock inode to be replaced while an owner holds it.
        options.share_mode(0x1 | 0x2);
    }
    let file = options
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !checked(&path)?.is_file() {
        return Err("History lock is not a regular file".into());
    }
    file.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => "This project's history is in use by another Studio or Faultline window. Stop its history activity before clearing or opening recordings here.".into(),
        fs::TryLockError::Error(e) => format!("Cannot lock project history: {e}"),
    })?;
    ignore_root(&root)?;
    Ok(Arc::new(Lease { root, _file: file }))
}

pub(crate) fn root(project: &Path) -> PathBuf {
    project.join(".bkpt").join("trace-history")
}
fn checked(path: &Path) -> Result<fs::Metadata, String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(format!("Refusing linked path {}", path.display()));
        }
    }
    if metadata.file_type().is_symlink() {
        return Err(format!("Refusing linked path {}", path.display()));
    }
    Ok(metadata)
}
fn safe_root(project: &Path, create: bool) -> Result<PathBuf, String> {
    let project = project.canonicalize().map_err(|e| e.to_string())?;
    let mut path = project.clone();
    for part in [".bkpt", "trace-history"] {
        path.push(part);
        if create && !path.exists() {
            fs::create_dir(&path).map_err(|e| e.to_string())?;
        }
        if !checked(&path)?.is_dir() {
            return Err("History location is not a directory".into());
        }
        if !path
            .canonicalize()
            .map_err(|e| e.to_string())?
            .starts_with(&project)
        {
            return Err("History location escapes the project".into());
        }
    }
    Ok(path)
}
pub(crate) fn allocate(project: &Path, arch: &str) -> Result<PathBuf, String> {
    let root = safe_root(project, true)?;
    ignore_root(&root)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis();
    Ok(root.join(format!(
        "{}-{stamp}-{}",
        if arch == "riscv" { "ntrace" } else { "etm" },
        std::process::id()
    )))
}
fn ignore_root(root: &Path) -> Result<(), String> {
    use std::io::Write;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join(".gitignore"))
    {
        Ok(mut file) => file.write_all(b"*\n").map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}
pub(crate) fn mark(project: &Path, session: &Path) -> Result<(), String> {
    use std::io::Write;
    let root = safe_root(project, false)?;
    if session.parent() != Some(root.as_path()) || !checked(session)?.is_dir() {
        return Err("Invalid history session directory".into());
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(session.join(MARKER))
        .and_then(|mut f| f.write_all(MARKER_BYTES))
        .map_err(|e| e.to_string())
}
fn owned(session: &Path) -> bool {
    let marker = session.join(MARKER);
    checked(&marker).is_ok_and(|m| m.is_file() && m.len() == MARKER_BYTES.len() as u64)
        && fs::read(marker).is_ok_and(|bytes| bytes == MARKER_BYTES)
}
fn known_artifacts(session: &Path, files: &[PathBuf], dirs: &[PathBuf]) -> bool {
    files.iter().all(|path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        matches!(
            name.as_ref(),
            MARKER
                | "image.elf"
                | "source.json"
                | "capture.json"
                | "capture.etmcap"
                | "capture.ntrcap"
                | "history.vadb"
                | "history.vadb-wal"
                | "history.vadb-shm"
                | "history.vadb-journal"
        )
    }) && dirs.iter().all(|path| {
        path == session
            || path.file_name().is_some_and(|name| {
                let name = name.to_string_lossy();
                name == "decoded"
                    || name
                        .strip_prefix("snapshot-")
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
    })
}
fn walk(
    path: &Path,
    entries: &mut usize,
    depth: usize,
    files: &mut Vec<PathBuf>,
    dirs: &mut Vec<PathBuf>,
) -> Result<u64, String> {
    *entries += 1;
    if *entries > MAX_ENTRIES || depth > 12 {
        return Err("Recording scan limit reached; clear a smaller session".into());
    }
    let metadata = checked(path)?;
    if metadata.is_file() {
        files.push(path.to_owned());
        return Ok(metadata.len());
    }
    if !metadata.is_dir() {
        return Err(format!("Unsupported recording entry {}", path.display()));
    }
    let mut bytes = 0u64;
    for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
        bytes = bytes.saturating_add(walk(
            &entry.map_err(|e| e.to_string())?.path(),
            entries,
            depth + 1,
            files,
            dirs,
        )?);
    }
    dirs.push(path.to_owned());
    Ok(bytes)
}
pub(crate) fn scan(project: &Path) -> Result<HistoryStore, String> {
    let mut store = HistoryStore {
        root: root(project),
        ..Default::default()
    };
    if !store.root.exists() {
        return Ok(store);
    }
    let root = safe_root(project, false)?;
    store.root = root.clone();
    let mut entries = 0;
    for item in fs::read_dir(&root).map_err(|e| e.to_string())? {
        let path = item.map_err(|e| e.to_string())?.path();
        if path
            .file_name()
            .is_some_and(|n| n == ".gitignore" || n == LOCK)
        {
            continue;
        }
        let mut files = vec![];
        let mut dirs = vec![];
        let result = walk(&path, &mut entries, 0, &mut files, &mut dirs);
        let removable = result.is_ok() && owned(&path) && known_artifacts(&path, &files, &dirs);
        if result.is_ok() && !removable {
            store.errors.push(format!(
                "{} contains unowned or unknown files; preserved",
                path.display()
            ));
        }
        let bytes = match result {
            Ok(bytes) => bytes,
            Err(e) => {
                store.errors.push(e);
                0
            }
        };
        store.bytes = store.bytes.saturating_add(bytes);
        store.sessions.push(HistorySession {
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            path,
            bytes,
            removable,
        });
        if entries > MAX_ENTRIES || store.sessions.len() >= 256 {
            store.truncated = true;
            break;
        }
    }
    store.sessions.sort_by(|a, b| b.name.cmp(&a.name));
    Ok(store)
}
pub(crate) fn delete(project: &Path, session: &Path, lease: &Lease) -> Result<(), String> {
    let root = safe_root(project, false)?;
    if lease.root != root {
        return Err("The history lease belongs to another project".into());
    }
    let session = session.to_path_buf();
    if session.parent() != Some(root.as_path())
        || !owned(&session)
        || !checked(&session)?.is_dir()
        || !session
            .canonicalize()
            .map_err(|e| e.to_string())?
            .starts_with(root.canonicalize().map_err(|e| e.to_string())?)
    {
        return Err("Only owned recording sessions directly inside this project's trace-history folder can be cleared".into());
    }
    let mut files = vec![];
    let mut dirs = vec![];
    walk(&session, &mut 0, 0, &mut files, &mut dirs)?;
    if !known_artifacts(&session, &files, &dirs) {
        return Err("Unknown files were added to this session; preserved for manual review".into());
    }
    // Validate the entire tree before removing anything. Recheck each parent
    // immediately before removal; never call recursive deletion on an unchecked tree.
    let marker = session.join(MARKER);
    for path in files.into_iter().filter(|path| path != &marker) {
        let mut parent = path.parent();
        while let Some(p) = parent {
            checked(p)?;
            if p == root {
                break;
            }
            parent = p.parent();
        }
        checked(&path)?;
        fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    for path in dirs.into_iter().filter(|path| path != &session) {
        checked(&path)?;
        fs::remove_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    checked(&marker)?;
    fs::remove_file(&marker).map_err(|e| e.to_string())?;
    if let Err(e) = fs::remove_dir(&session) {
        let _ = fs::write(marker, MARKER_BYTES);
        return Err(format!("{}: {e}", session.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn project() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "bkpt-history-store-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        fs::create_dir(&p).unwrap();
        p
    }
    #[test]
    fn raw_ntrace_decoded_database_and_shared_elf_are_counted_and_removed_together() {
        let p = project();
        let lease = acquire(&p).unwrap();
        let session = allocate(&p, "riscv").unwrap();
        fs::create_dir_all(session.join("snapshot-1/decoded")).unwrap();
        mark(&p, &session).unwrap();
        for (name, bytes) in [
            ("image.elf", 23),
            ("snapshot-1/capture.ntrcap", 31),
            ("snapshot-1/decoded/history.vadb", 47),
        ] {
            fs::write(session.join(name), vec![0; bytes]).unwrap();
        }
        let catalog = scan(&p).unwrap();
        assert_eq!(catalog.bytes, 101 + MARKER_BYTES.len() as u64);
        assert!(catalog.sessions[0].removable);
        delete(&p, &session, &lease).unwrap();
        assert!(!session.exists());
        assert!(scan(&p).unwrap().sessions.is_empty());
        drop(lease);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn unknown_files_and_unowned_siblings_are_preserved_before_any_removal() {
        let p = project();
        let lease = acquire(&p).unwrap();
        let session = allocate(&p, "arm").unwrap();
        fs::create_dir(&session).unwrap();
        mark(&p, &session).unwrap();
        fs::write(session.join("image.elf"), b"frozen").unwrap();
        fs::write(session.join("my-notes.txt"), b"keep").unwrap();
        assert!(delete(&p, &session, &lease).is_err());
        assert!(session.join("image.elf").exists());
        assert!(!scan(&p).unwrap().sessions[0].removable);
        assert!(delete(&p, &p, &lease).is_err());
        drop(lease);
        fs::remove_dir_all(p).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn linked_recording_tree_is_never_followed_or_deleted() {
        let p = project();
        let lease = acquire(&p).unwrap();
        let outside = project();
        let session = allocate(&p, "riscv").unwrap();
        fs::create_dir(&session).unwrap();
        mark(&p, &session).unwrap();
        fs::write(outside.join("image.elf"), b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, session.join("snapshot-1")).unwrap();
        assert!(delete(&p, &session, &lease).is_err());
        assert!(outside.join("image.elf").exists());
        drop(lease);
        fs::remove_dir_all(p).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn lease_probe_process() {
        let Some(project) = std::env::var_os("BKPT_HISTORY_LEASE_TEST_PROJECT") else {
            return;
        };
        let result = acquire(Path::new(&project));
        if std::env::var_os("BKPT_HISTORY_LEASE_TEST_BUSY").is_some() {
            assert!(result.unwrap_err().contains("in use by another"));
        } else {
            drop(result.unwrap());
        }
    }

    fn probe_process(project: &Path, busy: bool) {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "history_store::tests::lease_probe_process",
                "--nocapture",
            ])
            .env("BKPT_HISTORY_LEASE_TEST_PROJECT", project);
        if busy {
            command.env("BKPT_HISTORY_LEASE_TEST_BUSY", "1");
        } else {
            command.env_remove("BKPT_HISTORY_LEASE_TEST_BUSY");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "lease probe did not run"
        );
    }

    #[test]
    fn lease_excludes_other_handles_and_processes_until_last_arc_drops() {
        let p = project();
        let lease = acquire(&p).unwrap();
        let task = Arc::clone(&lease);
        assert!(acquire(&p).unwrap_err().contains("in use by another"));
        probe_process(&p, true);
        assert!(scan(&p).unwrap().sessions.is_empty());
        assert_eq!(fs::read(root(&p).join(".gitignore")).unwrap(), b"*\n");
        drop(lease);
        assert!(acquire(&p).is_err());
        drop(task);
        probe_process(&p, false);
        drop(acquire(&p).unwrap());
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn deletion_rejects_a_lease_for_another_project() {
        let p = project();
        let other = project();
        let lease = acquire(&other).unwrap();
        let session = allocate(&p, "arm").unwrap();
        fs::create_dir(&session).unwrap();
        mark(&p, &session).unwrap();
        assert!(delete(&p, &session, &lease)
            .unwrap_err()
            .contains("another project"));
        assert!(owned(&session));
        drop(lease);
        fs::remove_dir_all(p).unwrap();
        fs::remove_dir_all(other).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn locked_recording_file_preserves_marker_and_can_be_deleted_on_retry() {
        use std::os::windows::fs::OpenOptionsExt;
        let p = project();
        let lease = acquire(&p).unwrap();
        let session = allocate(&p, "riscv").unwrap();
        fs::create_dir_all(session.join("snapshot-1/decoded")).unwrap();
        mark(&p, &session).unwrap();
        fs::write(session.join("image.elf"), b"image").unwrap();
        let database = session.join("snapshot-1/decoded/history.vadb");
        fs::write(&database, b"recording").unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&database)
            .unwrap();
        assert!(delete(&p, &session, &lease).is_err());
        assert!(owned(&session));
        assert!(database.exists());
        drop(held);
        delete(&p, &session, &lease).unwrap();
        assert!(!session.exists());
        drop(lease);
        fs::remove_dir_all(p).unwrap();
    }
}
