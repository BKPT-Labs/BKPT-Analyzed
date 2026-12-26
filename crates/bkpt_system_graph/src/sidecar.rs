// SPDX-License-Identifier: GPL-3.0-or-later
use super::view_file;
use anyhow::{Result, ensure};
use sha2::{Digest as _, Sha256};
use std::{
    io::Read as _,
    path::{Path, PathBuf},
};
use util::ResultExt as _;

/// A path without the Windows verbatim prefix that canonical paths carry,
/// so it compares with the paths the project and the editor use.
pub fn plain_path(path: &std::path::Path) -> std::path::PathBuf {
    let text = path.to_string_lossy();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        std::path::PathBuf::from(format!(r"\\{share}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        std::path::PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// The destination changed on disk since Studio last read or wrote it.
#[derive(Debug)]
pub struct ChangedOnDisk(String);

impl std::fmt::Display for ChangedOnDisk {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ChangedOnDisk {}

/// Held while one Studio window checks and replaces a sidecar, so two
/// windows starting from the same digest cannot both replace it.
struct SidecarLock(PathBuf);

/// A lock left by a Studio that stopped while writing is taken over after
/// this long.
const STALE_LOCK: std::time::Duration = std::time::Duration::from_secs(30);

impl SidecarLock {
    fn take(sidecar: &Path, conflict: &str) -> Result<Self> {
        let path = sidecar.with_file_name(format!("{}.lock", view_file::file_name(sidecar)));
        for _ in 0..2 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(Self(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = path
                        .metadata()
                        .and_then(|metadata| metadata.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age > STALE_LOCK);
                    if !stale {
                        break;
                    }
                    std::fs::remove_file(&path)?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(anyhow::Error::new(ChangedOnDisk(conflict.to_owned())))
    }
}

impl Drop for SidecarLock {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).log_err();
    }
}

/// Refuses a write to `destination` unless, with links and `..` resolved,
/// it is inside the project folder `root`: a junction, a symbolic link or
/// a `..` inside the project must not lead a write out of it.
pub fn ensure_inside(root: &Path, destination: &Path) -> Result<()> {
    use anyhow::Context as _;
    let canonical = |path: &Path| -> Result<PathBuf> {
        Ok(plain_path(&std::fs::canonicalize(path).with_context(|| format!("Cannot read {}", path.display()))?))
    };
    let root = canonical(root)?;
    let parent = destination
        .parent()
        .ok_or_else(|| anyhow::anyhow!("{} has no folder", destination.display()))?;
    let folder = canonical(parent)?;
    let existing = if destination.exists() { Some(canonical(destination)?) } else { None };
    ensure!(
        resolved_inside(&root, &folder, existing.as_deref()),
        "{} resolves outside the project folder {}, so nothing was written",
        destination.display(),
        root.display()
    );
    Ok(())
}

/// Whether a write lands inside `root`: the folder the file is staged and
/// renamed in must be inside it, and so must what an existing file resolves
/// to. A link inside the project never makes an outside folder acceptable.
fn resolved_inside(root: &Path, folder: &Path, existing: Option<&Path>) -> bool {
    folder.starts_with(root) && existing.is_none_or(|target| target.starts_with(root))
}

/// Whether a sidecar write was refused because the file changed on disk.
pub fn changed_on_disk(error: &anyhow::Error) -> bool {
    error.downcast_ref::<ChangedOnDisk>().is_some()
}

/// Replaces a sidecar beside the graph only while it still has the digest
/// Studio last read (`None`: Studio believes there is none). Anything else
/// is a `ChangedOnDisk` carrying `conflict`, and the file is left as it is.
pub fn replace_sidecar(path: &Path, bytes: &[u8], expected: Option<&str>, conflict: &str) -> Result<()> {
    let conflict_error = || anyhow::Error::new(ChangedOnDisk(conflict.to_owned()));
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Missing destination directory"))?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(&mut staged, bytes)?;
    staged.as_file().sync_all()?;
    let _lock = SidecarLock::take(path, conflict)?;
    match (expected, path.try_exists()?) {
        (None, true) | (Some(_), false) => Err(conflict_error()),
        (None, false) => match staged.persist_noclobber(path) {
            Ok(_) => Ok(()),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Err(conflict_error()),
            Err(error) => Err(error.into()),
        },
        (Some(hash), true) => {
            // The digest is read again under the lock, right before the
            // rename. A writer outside Studio that replaces the file in the
            // instant between this read and the rename is an accepted limit.
            if digest(&read(path)?) != hash {
                return Err(conflict_error());
            }
            staged.persist(path)?;
            Ok(())
        }
    }
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Whether `text` has the form of a SHA-256 digest.
pub fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.chars().all(|character| character.is_ascii_hexdigit())
}

pub fn read(path: &Path) -> Result<Vec<u8>> {
    ensure!(
        path.metadata()?.is_file(),
        "Expected a regular assembly file"
    );
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 1024 * 1024, "Assembly exceeds 1 MiB");
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_write_is_inside_only_when_its_folder_and_any_existing_file_are() {
        use std::path::Path;
        let root = Path::new("/work/project");
        let inside = super::resolved_inside;
        assert!(inside(root, Path::new("/work/project/graphs"), None));
        assert!(inside(root, Path::new("/work/project/graphs"), Some(Path::new("/work/project/graphs/a.links.json"))));
        assert!(
            !inside(root, Path::new("/work/elsewhere"), Some(Path::new("/work/project/graphs/a.links.json"))),
            "a link inside the project does not admit a folder outside it"
        );
        assert!(!inside(root, Path::new("/work/project/graphs"), Some(Path::new("/etc/passwd"))));
    }
}
