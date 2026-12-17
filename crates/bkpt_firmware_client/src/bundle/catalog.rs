// SPDX-License-Identifier: GPL-3.0-or-later

//! Per-user capability catalogs. Only the application's own firmware tool can
//! open a pack. Archive entries never supply paths, commands or executables.

use super::{Runtime, explicit_runtime, is_link, read_bounded, sha256_file, write_atomic};
use crate::{
    command::{self, FirmwareTool, QUERY_TIMEOUT},
    graph,
};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::{Mutex, atomic::AtomicBool},
    time::SystemTime,
};
use tempfile::NamedTempFile;
use zip::ZipArchive;

// Match the architecture database limit enforced by bkpt-fw.
const MAX_DATABASE: u64 = 64 * 1024 * 1024;
const MAX_MANIFEST: u64 = 16 * 1024;
const MAX_INDEX: u64 = 1024 * 1024;
const DATABASE: &str = "architecture.sqlite";
const MANIFEST: &str = "manifest.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogInfo {
    schema: u32,
    pub id: String,
    pub version: String,
    pub targets: Vec<String>,
    pub sha256: String,
    bytes: u64,
}

impl CatalogInfo {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == 1,
            "Unsupported catalog format. Download a compatible pack."
        );
        let valid_label = |value: &str| {
            (1..=128).contains(&value.len())
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        ensure!(
            valid_label(&self.id) && !self.id.contains('.') && valid_label(&self.version),
            "Invalid catalog ID or version"
        );
        command::review(&[
            "architecture".into(),
            "discover".into(),
            "--catalog".into(),
            self.id.clone(),
        ])?;
        ensure!(
            !self.targets.is_empty()
                && self.targets.iter().all(|id| valid_label(id))
                && self.targets.iter().collect::<BTreeSet<_>>().len() == self.targets.len(),
            "Invalid or duplicate target IDs in catalog"
        );
        ensure!(
            (1..=MAX_DATABASE).contains(&self.bytes)
                && self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "Invalid capability database size or SHA-256"
        );
        Ok(())
    }

    fn database(&self, root: &Path) -> PathBuf {
        root.join(format!("{}.sqlite", self.sha256))
    }
}

fn archive(path: &Path) -> Result<(ZipArchive<File>, CatalogInfo)> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !is_link(&metadata) && metadata.len() <= MAX_DATABASE + MAX_INDEX,
        "Select a regular .bkptcatalog file of at most 65 MiB"
    );
    let mut archive =
        ZipArchive::new(File::open(path)?).context("Cannot open this catalog pack")?;
    ensure!(
        archive.len() == 2 && !archive.has_duplicate_names(),
        "Expected only a manifest and a capability database"
    );
    archive.validate_header_consistency()?;
    ensure!(
        !archive.has_overlapping_files()?,
        "Overlapping catalog entries"
    );
    let mut bytes = Vec::new();
    {
        let entry = archive
            .by_name(MANIFEST)
            .context("Missing catalog manifest")?;
        ensure!(
            entry.is_file() && entry.size() <= MAX_MANIFEST,
            "Invalid catalog manifest"
        );
        entry.take(MAX_MANIFEST + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_MANIFEST,
            "Catalog manifest is too large"
        );
    }
    let info: CatalogInfo = serde_json::from_slice(&bytes).context("Invalid catalog manifest")?;
    info.validate()?;
    {
        let database = archive
            .by_name(DATABASE)
            .context("Missing capability database")?;
        ensure!(
            database.is_file() && database.size() == info.bytes,
            "Invalid capability database"
        );
    }
    Ok((archive, info))
}

pub fn inspect(path: &Path) -> Result<CatalogInfo> {
    archive(path).map(|(_, info)| info)
}

pub fn index_path(data: &Path) -> PathBuf {
    data.join("catalogs").join("installed.json")
}

pub fn installed(data: &Path) -> Result<Vec<CatalogInfo>> {
    let path = index_path(data);
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let entries: Vec<CatalogInfo> = serde_json::from_slice(&read_bounded(&path, MAX_INDEX)?)
        .context("Cannot read the installed catalog list")?;
    let mut ids = BTreeSet::new();
    for entry in &entries {
        entry.validate()?;
        ensure!(ids.insert(&entry.id), "Duplicate installed catalog ID");
    }
    Ok(entries)
}

fn lock_file(root: &Path, name: &str) -> Result<File> {
    fs::create_dir_all(root)?;
    ensure!(
        !is_link(&fs::symlink_metadata(root)?),
        "The catalog directory is a link"
    );
    Ok(File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(name))?)
}

fn lock(root: &Path) -> Result<File> {
    let file = lock_file(root, "install.lock")?;
    file.try_lock()
        .context("Catalogs are being updated in another window. Try again.")?;
    Ok(file)
}

// A graph takes multiple bkpt-fw invocations. Protect the paths in its route
// file across those invocations, including the gaps between child processes.
fn retire_lock(root: &Path) -> Result<File> {
    let file = lock_file(root, "readers.lock")?;
    file.try_lock()
        .context("Studio is reading firmware catalogs. Try again when the query finishes.")?;
    Ok(file)
}

fn publish(data: &Path, entries: &[CatalogInfo], previous: Option<&CatalogInfo>) -> Result<()> {
    let root = data.join("catalogs");
    let bytes = serde_json::to_vec(entries)?;
    ensure!(
        bytes.len() as u64 <= MAX_INDEX,
        "The installed catalog list is full"
    );
    let mut pending = NamedTempFile::new_in(&root)?;
    pending.write_all(&bytes)?;
    pending.as_file().sync_all()?;
    pending
        .persist(index_path(data))
        .context("Cannot save the installed catalog list")?;
    // Readers always see a complete index. A file still in use on Windows may
    // be left behind, but it must never roll back a successful publication.
    if let Some(old) = previous
        && !entries.iter().any(|entry| entry.sha256 == old.sha256)
        && let Err(error) = fs::remove_file(old.database(&root))
        && error.kind() != io::ErrorKind::NotFound
    {
        log::warn!("Cannot reclaim the previous capability database: {error}");
    }
    Ok(())
}

pub fn remove(data: &Path, expected: &CatalogInfo) -> Result<()> {
    let _lock = lock(&data.join("catalogs"))?;
    let mut entries = installed(data)?;
    ensure!(
        entries.contains(expected),
        "This catalog changed. Reopen the catalog list."
    );
    entries.retain(|entry| entry != expected);
    let _readers = retire_lock(&data.join("catalogs"))?;
    publish(data, &entries, Some(expected))
}

fn verify_targets(engine: &Path, directory: &Path, path: &Path, info: &CatalogInfo) -> Result<()> {
    let config = directory.join("routes.json");
    write_atomic(
        &config,
        &json!({"schema": 1, "architecture_catalogs": {(&info.id): serde_json::to_value(path)?}}),
    )?;
    let tool = FirmwareTool {
        executable: engine.to_path_buf(),
        config,
        cmake: None,
        path_prefix: Vec::new(),
    };
    let mut query = |arguments: &[String]| {
        let reviewed = command::review(arguments)?;
        Ok(tool
            .run(&reviewed, directory, QUERY_TIMEOUT, &AtomicBool::new(false))?
            .value)
    };
    let targets = graph::targets(&mut query, &info.id)
        .context("The bundled bkpt-fw could not read this catalog. Download a compatible pack.")?;
    let actual: BTreeSet<_> = targets.iter().map(|target| &target.id).collect();
    ensure!(
        actual == info.targets.iter().collect() && targets.len() == info.targets.len(),
        "The advertised targets differ from the capability database"
    );
    Ok(())
}

pub fn install(
    data: &Path,
    engine: &Path,
    path: &Path,
    expected: &CatalogInfo,
    expected_previous: Option<&CatalogInfo>,
) -> Result<()> {
    let (mut archive, info) = archive(path)?;
    ensure!(
        info == *expected,
        "The selected catalog changed. Select the file again."
    );
    let root = data.join("catalogs");
    let _lock = lock(&root)?;
    let mut entries = installed(data)?;
    let previous = entries.iter().find(|entry| entry.id == info.id).cloned();
    ensure!(
        previous.as_ref() == expected_previous,
        "The installed version changed. Select the file again."
    );
    for other in entries.iter().filter(|other| other.id != info.id) {
        ensure!(
            !other.targets.iter().any(|target| info
                .targets
                .iter()
                .any(|id| id.eq_ignore_ascii_case(target))),
            "A target in this pack is already provided by {}. Remove that catalog before replacing it.",
            other.id
        );
    }
    let staging = tempfile::tempdir_in(&root)?;
    let pending = staging.path().join(DATABASE);
    {
        let mut database = archive.by_name(DATABASE)?.take(info.bytes + 1);
        let mut file = File::create_new(&pending)?;
        ensure!(
            io::copy(&mut database, &mut file)? == info.bytes,
            "Incomplete capability database"
        );
        file.sync_all()?;
    }
    ensure!(
        sha256_file(&pending)?.0 == info.sha256,
        "Catalog checksum mismatch. Download the pack again."
    );
    verify_targets(engine, staging.path(), &pending, &info)?;
    entries.retain(|entry| entry.id != info.id);
    let destination = info.database(&root);
    let _readers = previous.as_ref().map(|_| retire_lock(&root)).transpose()?;
    if checked_database(&root, &info).is_err() {
        fs::rename(&pending, &destination)?;
    }
    entries.push(info);
    // Keep the old database reachable until the single atomic index replacement.
    publish(data, &entries, previous.as_ref())
}

fn checked_database(root: &Path, info: &CatalogInfo) -> Result<PathBuf> {
    let path = info.database(root);
    let stat = fs::symlink_metadata(&path)?;
    ensure!(
        stat.is_file() && !is_link(&stat) && stat.len() == info.bytes,
        "Invalid database file"
    );
    // The filename is the expected digest. Avoid hashing unchanged files on every
    // firmware request, and recheck all data after restarting Studio.
    static VERIFIED: Mutex<BTreeMap<PathBuf, SystemTime>> = Mutex::new(BTreeMap::new());
    let modified = stat.modified()?;
    if VERIFIED
        .lock()
        .is_ok_and(|known| known.get(&path) == Some(&modified))
    {
        return Ok(path);
    }
    ensure!(
        sha256_file(&path)?.0 == info.sha256,
        "Catalog checksum mismatch"
    );
    if let Ok(mut known) = VERIFIED.lock() {
        if known.len() >= 1024 {
            known.clear();
        }
        known.insert(path.clone(), modified);
    }
    Ok(path)
}

/// Keep the returned shared lock for the lifetime of this set of routes.
pub fn runtime(data: &Path, engine: &Path) -> Result<(Runtime, Vec<String>, File)> {
    let root = data.join("catalogs");
    const EMPTY: &str = "Install a firmware catalog to discover the capabilities of your hardware.";
    ensure!(index_path(data).try_exists()?, EMPTY);
    let reader = lock_file(&root, "readers.lock")?;
    reader
        .try_lock_shared()
        .context("Studio is updating firmware catalogs. Try again.")?;
    let entries = installed(data)?;
    ensure!(!entries.is_empty(), EMPTY);
    let mut routes = BTreeMap::new();
    let mut problems = Vec::new();
    for info in entries {
        match checked_database(&root, &info) {
            Ok(path) => {
                routes.insert(info.id, path);
            }
            Err(error) => problems.push(format!("Reinstall {} ({error:#})", info.id)),
        }
    }
    ensure!(!routes.is_empty(), "{}", problems.join("\n"));
    let value = json!({"schema": 1, "architecture_catalogs": serde_json::to_value(routes)?});
    let key = Sha256::digest(serde_json::to_vec(&value)?);
    let path = root.join(format!("routes-{key:x}.json"));
    write_atomic(&path, &value)?;
    Ok((
        explicit_runtime(engine, &path, None, None, None)?,
        problems,
        reader,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{CapabilityGraph, NodeKind};
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn pack(path: &Path, id: &str, extra: bool) -> Result<()> {
        write_pack(path, id, extra, "0".repeat(64))
    }

    fn write_pack(path: &Path, id: &str, extra: bool, sha256: String) -> Result<()> {
        let mut writer = ZipWriter::new(File::create(path)?);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let manifest = json!({
            "schema": 1, "id": id, "version": "1", "targets": ["board"],
            "sha256": sha256, "bytes": 3
        });
        writer.start_file(MANIFEST, options)?;
        writer.write_all(&serde_json::to_vec(&manifest)?)?;
        writer.start_file(DATABASE, options)?;
        writer.write_all(b"bad")?;
        if extra {
            writer.start_file("../surprise", options)?;
            writer.write_all(b"outside")?;
        }
        writer.finish()?;
        Ok(())
    }

    #[test]
    fn rejects_unlisted_files_and_unsafe_route_names() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("test.bkptcatalog");
        pack(&path, "route", true)?;
        assert!(inspect(&path).is_err());
        for id in [
            "../outside",
            "C:/unsafe",
            "--config",
            ".",
            "",
            "installed.json",
            "install.lock",
        ] {
            pack(&path, id, false)?;
            assert!(inspect(&path).is_err(), "accepted {id}");
        }
        Ok(())
    }

    #[test]
    fn invalid_updates_and_stale_removals_preserve_the_active_catalog() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path();
        let root = data.join("catalogs");
        let path = data.join("example.bkptcatalog");
        pack(&path, "a", false)?;
        let incoming = inspect(&path)?;
        let mut previous = incoming.clone();
        previous.version = "0".to_owned();
        previous.sha256 = "1".repeat(64);
        fs::create_dir(&root)?;
        fs::write(previous.database(&root), b"old")?;
        publish(data, std::slice::from_ref(&previous), None)?;
        let update = |expected| install(data, Path::new("absent"), &path, &incoming, expected);
        assert!(
            update(None)
                .expect_err("concurrent change")
                .to_string()
                .contains("changed")
        );
        assert!(
            update(Some(&previous))
                .expect_err("bad data")
                .to_string()
                .contains("checksum")
        );
        assert!(remove(data, &incoming).is_err());
        let held = lock(&root)?;
        assert!(remove(data, &previous).is_err());
        drop(held);
        pack(&path, "changed", false)?;
        assert!(
            update(Some(&previous))
                .expect_err("changed file")
                .to_string()
                .contains("changed")
        );
        assert_eq!(fs::read(previous.database(&root))?, b"old");
        assert_eq!(installed(data)?, vec![previous]);
        Ok(())
    }

    #[test]
    fn different_routes_cannot_register_the_same_target() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path();
        let path = data.join("another.bkptcatalog");
        pack(&path, "second", false)?;
        let incoming = inspect(&path)?;
        let mut first = incoming.clone();
        first.id = "first".into();
        fs::create_dir(data.join("catalogs"))?;
        publish(data, std::slice::from_ref(&first), None)?;
        let error = install(data, Path::new("absent"), &path, &incoming, None)
            .expect_err("one owner per target");
        assert!(error.to_string().contains("already provided by first"));
        assert_eq!(installed(data)?, vec![first]);
        Ok(())
    }

    fn capabilities(data: &Path, engine: &Path, pack: &CatalogInfo) -> Result<usize> {
        let (runtime, _, _reader) = runtime(data, engine)?;
        let tool = FirmwareTool {
            executable: runtime.firmware_tool,
            config: runtime.firmware_config,
            cmake: None,
            path_prefix: Vec::new(),
        };
        let mut run = |args: &[String]| {
            let reviewed = command::review(args)?;
            Ok(tool
                .run(
                    &reviewed,
                    &runtime.directory,
                    QUERY_TIMEOUT,
                    &AtomicBool::new(false),
                )?
                .value)
        };
        let graph =
            CapabilityGraph::load(&mut run, &pack.id, pack.targets.first().context("target")?)?;
        ensure!(!graph.edges.is_empty(), "Empty graph");
        Ok(graph
            .nodes
            .iter()
            .filter(|node| node.kind == NodeKind::Capability)
            .count())
    }

    #[test]
    fn real_packs_install_update_reopen_and_remove_independently() -> Result<()> {
        let Some(folder) = std::env::var_os("BKPT_CATALOG_PACK_TEST").map(PathBuf::from) else {
            return Ok(());
        };
        let engine = folder.join(format!("bkpt-fw{}", std::env::consts::EXE_SUFFIX));
        let temp = tempfile::tempdir()?;
        let data = temp.path();
        let add = |filename: &str, previous| -> Result<CatalogInfo> {
            let path = folder.join(filename);
            let info = inspect(&path)?;
            install(data, &engine, &path, &info, previous)?;
            Ok(info)
        };
        let first = add("c5-capabilities-5.bkptcatalog", None)?;
        assert_eq!(capabilities(data, &engine, &first)?, 23);
        let invalid = data.join("invalid.bkptcatalog");
        write_pack(
            &invalid,
            &first.id,
            false,
            format!("{:x}", Sha256::digest(b"bad")),
        )?;
        let error = install(data, &engine, &invalid, &inspect(&invalid)?, Some(&first))
            .expect_err("a valid checksum cannot make an invalid database usable");
        assert!(error.to_string().contains("bkpt-fw"), "{error:#}");
        assert_eq!(installed(data)?, vec![first.clone()]);
        let other = add("g5-capabilities-3.bkptcatalog", None)?;
        let (_, _, reader) = runtime(data, &engine)?;
        assert_eq!(capabilities(data, &engine, &other)?, 9);
        assert!(remove(data, &first).is_err());
        assert!(add("c5-capabilities-6.bkptcatalog", Some(&first)).is_err());
        assert_eq!(capabilities(data, &engine, &first)?, 23);
        drop(reader);
        let updated = add("c5-capabilities-6.bkptcatalog", Some(&first))?;
        assert_eq!(capabilities(data, &engine, &updated)?, 25);
        assert_eq!(capabilities(data, &engine, &other)?, 9);
        assert!(remove(data, &first).is_err());
        let damaged = updated.database(&data.join("catalogs"));
        let file = File::options().write(true).open(&damaged)?;
        file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(60))?;
        (&file).write_all(b"BAD")?;
        drop(file);
        assert_eq!(runtime(data, &engine)?.1.len(), 1);
        assert_eq!(capabilities(data, &engine, &other)?, 9);
        fs::remove_file(damaged)?;
        assert_eq!(capabilities(data, &engine, &other)?, 9);
        remove(data, &updated)?;
        assert_eq!(installed(data)?, vec![other.clone()]);
        assert_eq!(capabilities(data, &engine, &other)?, 9);
        remove(data, &other)?;
        assert!(installed(data)?.is_empty());
        assert!(runtime(data, &engine).is_err());
        Ok(())
    }
}
