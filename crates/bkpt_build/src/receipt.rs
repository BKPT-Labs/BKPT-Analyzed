// SPDX-License-Identifier: GPL-3.0-or-later

use crate::cmake_driver::{STATE_LIMIT, check_inputs, file_fingerprint, fingerprint, read_bounded};
use anyhow::{Context as _, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Read as _,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Debug)]
pub(crate) enum Guard {
    Cmake {
        native: Option<Arc<crate::native_cmake::Prepared>>,
        tool_source: Option<Arc<crate::cubecli::Resolved>>,
    },
    External(Arc<crate::external::Guard>),
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltArtifact {
    pub path: PathBuf,
    pub fingerprint: String,
    pub operation: String,
    pub state: PathBuf,
    #[serde(skip)]
    pub(crate) source_changed: Arc<AtomicBool>,
    #[serde(skip)]
    pub(crate) auxiliary: bool,
    #[serde(skip)]
    pub(crate) settings: Option<Arc<crate::storage::WorkspaceSettings>>,
    #[serde(skip)]
    pub(crate) guard: Guard,
}

impl BuiltArtifact {
    pub fn verify(&self) -> Result<()> {
        self.verify_operation()?;
        ensure!(
            (if let Guard::External(guard) = &self.guard {
                guard.fingerprint(&self.path)?
            } else if self.auxiliary {
                file_fingerprint(&self.path)?
            } else {
                fingerprint(&self.path)?
            }) == self.fingerprint,
            "Built image changed; build again before programming or debugging"
        );
        Ok(())
    }

    fn verify_operation(&self) -> Result<()> {
        verify_operations(&[self], &AtomicBool::new(false))
    }

    /// Consume these bytes instead of reopening a mutable build output.
    pub fn verified_bytes(&self) -> Result<Vec<u8>> {
        let mut bytes = verify_batch(&[self], &AtomicBool::new(false), 1024 * 1024 * 1024)?;
        Ok(bytes.pop().context("Verified image is missing")?.to_vec())
    }
}

pub(crate) fn cancelled(flag: &AtomicBool) -> Result<()> {
    ensure!(
        !flag.load(Ordering::Acquire),
        "Image verification cancelled"
    );
    Ok(())
}

/// Run on a background executor. Guards shared by several images are checked
/// once before and once after reading the entire set, never once per image.
pub fn verify_batch(
    artifacts: &[&BuiltArtifact],
    cancel: &AtomicBool,
    byte_limit: usize,
) -> Result<Vec<Arc<[u8]>>> {
    ensure!(
        !artifacts.is_empty() && artifacts.len() <= 512,
        "Select 1..512 images"
    );
    ensure!(
        byte_limit > 0 && byte_limit <= 1024 * 1024 * 1024,
        "Invalid image-set byte limit"
    );
    verify_operations(artifacts, cancel)?;
    let mut remaining = byte_limit;
    let mut unique = BTreeMap::<(PathBuf, String), Arc<[u8]>>::new();
    let mut result = Vec::with_capacity(artifacts.len());
    for artifact in artifacts {
        cancelled(cancel)?;
        let key = (artifact.path.clone(), artifact.fingerprint.clone());
        if let Some(bytes) = unique.get(&key) {
            result.push(bytes.clone());
            continue;
        }
        // Preserve the external provider's containment and ancestor checks.
        if let Guard::External(guard) = &artifact.guard {
            guard.check_path(&artifact.path)?;
        }
        let bytes = read_image(&artifact.path, remaining, cancel)?;
        ensure!(
            format!("{:x}", Sha256::digest(&bytes)) == artifact.fingerprint,
            "Built image changed before use"
        );
        remaining -= bytes.len();
        let bytes: Arc<[u8]> = bytes.into();
        unique.insert(key, bytes.clone());
        result.push(bytes);
    }
    verify_operations(artifacts, cancel)?;
    Ok(result)
}

pub(crate) fn read_image(
    path: &std::path::Path,
    limit: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    visit_image(path, limit, cancel, |chunk| bytes.extend_from_slice(chunk))?;
    Ok(bytes)
}

pub(crate) fn hash_image(
    path: &std::path::Path,
    limit: usize,
    cancel: &AtomicBool,
) -> Result<(usize, String)> {
    let mut digest = Sha256::new();
    let count = visit_image(path, limit, cancel, |chunk| digest.update(chunk))?;
    Ok((count, format!("{:x}", digest.finalize())))
}

fn visit_image(
    path: &std::path::Path,
    limit: usize,
    cancel: &AtomicBool,
    mut consume: impl FnMut(&[u8]),
) -> Result<usize> {
    crate::cmake_driver::regular_or_absent(path)?;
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
        before.is_file() && before.len() <= limit as u64,
        "Image set exceeds its byte limit"
    );
    let mut total = 0;
    let mut buffer = [0u8; 65536];
    loop {
        cancelled(cancel)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        ensure!(
            total + count <= before.len() as usize,
            "Built image changed while reading"
        );
        consume(&buffer[..count]);
        total += count;
    }
    let after = file.metadata()?;
    ensure!(
        total as u64 == before.len()
            && before.len() == after.len()
            && before.modified()? == after.modified()?,
        "Built image changed while reading"
    );
    Ok(total)
}

pub fn verify_hashes(
    artifacts: &[&BuiltArtifact],
    cancel: &AtomicBool,
    byte_limit: usize,
) -> Result<()> {
    ensure!(
        !artifacts.is_empty() && artifacts.len() <= 512,
        "Select 1..512 images"
    );
    ensure!(
        byte_limit > 0 && byte_limit <= 1024 * 1024 * 1024,
        "Invalid image-set byte limit"
    );
    verify_operations(artifacts, cancel)?;
    let mut seen = BTreeSet::new();
    let mut remaining = byte_limit;
    for artifact in artifacts {
        cancelled(cancel)?;
        if !seen.insert((artifact.path.clone(), artifact.fingerprint.clone())) {
            continue;
        }
        if let Guard::External(guard) = &artifact.guard {
            guard.check_path(&artifact.path)?;
        }
        let (bytes, fingerprint) = hash_image(&artifact.path, remaining, cancel)?;
        ensure!(
            fingerprint == artifact.fingerprint,
            "Built image changed before use"
        );
        remaining -= bytes;
    }
    verify_operations(artifacts, cancel)
}

pub(crate) fn verify_operations(artifacts: &[&BuiltArtifact], cancel: &AtomicBool) -> Result<()> {
    let mut settings_seen = BTreeSet::new();
    let mut native_seen = BTreeSet::new();
    let mut tools_seen = BTreeSet::new();
    let mut external_seen = BTreeSet::new();
    let mut states_seen = BTreeSet::new();
    for artifact in artifacts {
        cancelled(cancel)?;
        ensure!(
            !artifact.source_changed.load(Ordering::Acquire),
            "Workspace inputs changed; build again before using this image"
        );
        if let Some(settings) = &artifact.settings {
            if settings_seen.insert(Arc::as_ptr(settings) as usize) {
                settings.refresh_debug_changes()?;
            }
        }
        match &artifact.guard {
            Guard::Cmake {
                native,
                tool_source,
            } => {
                if let Some(native) = native {
                    if native_seen.insert(Arc::as_ptr(native) as usize) {
                        native.verify_inputs()?;
                    }
                }
                if let Some(tools) = tool_source {
                    if tools_seen.insert(Arc::as_ptr(tools) as usize) {
                        tools.verify()?;
                    }
                }
            }
            Guard::External(guard) => {
                if external_seen.insert(Arc::as_ptr(guard) as usize) {
                    guard.verify(cancel)?;
                }
            }
        }
        cancelled(cancel)?;
        if !states_seen.insert((artifact.state.clone(), artifact.operation.clone())) {
            continue;
        }
        let state: Value = serde_json::from_slice(&read_bounded(&artifact.state, STATE_LIMIT)?)?;
        ensure!(
            state["requiresConfigure"] == false
                && state["lastSuccessfulOperation"].as_str() == Some(&artifact.operation),
            "This image's build result was invalidated by a later operation; build again"
        );
        let inputs: BTreeMap<PathBuf, String> = match artifact.guard {
            Guard::Cmake { .. } => {
                serde_json::from_value::<crate::cmake_driver::Qualification>(
                    state["qualification"].clone(),
                )
                .context("Build qualification is missing")?
                .inputs
            }
            Guard::External(_) => serde_json::from_value(state["qualification"]["inputs"].clone())
                .context("Build qualification is missing")?,
        };
        match &artifact.guard {
            Guard::External(guard) => ensure!(
                guard.qualified_tools(&inputs),
                "Build tool qualification changed"
            ),
            Guard::Cmake { .. } => check_inputs(&inputs)?,
        }
    }
    cancelled(cancel)
}
