// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::launch_cache;
use std::{fs, sync::atomic::AtomicBool, time::Duration};

fn marked(cache: &std::path::Path, name: &str) -> Result<std::path::PathBuf> {
    let path = cache.join(name);
    fs::create_dir(&path)?;
    fs::write(
        path.join("owner.json"),
        serde_json::to_vec(
            &serde_json::json!({"schemaVersion":1,"kind":"bkpt-launch","root":cache,"configuration":"dual"}),
        )?,
    )?;
    fs::write(path.join("lease.lock"), [])?;
    fs::write(path.join("image-0.elf"), b"image")?;
    Ok(path)
}

#[test]
fn sweeper_removes_only_inactive_marked_flat_directories() -> Result<()> {
    let cache = tempfile::tempdir()?;
    let inactive = marked(cache.path(), "launch-inactive")?;
    let active = marked(cache.path(), "launch-active")?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(active.join("lease.lock"))?;
    lock.try_lock()?;
    let unknown = marked(cache.path(), "launch-unknown")?;
    fs::write(unknown.join("user-file.txt"), b"keep")?;
    let incomplete = cache.path().join("launch-incomplete");
    fs::create_dir(&incomplete)?;
    fs::write(incomplete.join("image-0.elf"), b"keep")?;
    assert_eq!(
        launch_cache::prune(
            cache.path(),
            Duration::from_secs(600),
            &AtomicBool::new(false)
        )?
        .removed,
        0
    );
    let result = launch_cache::prune(cache.path(), Duration::ZERO, &AtomicBool::new(false))?;
    assert_eq!(result.removed, 1, "{result:?}");
    assert!(!inactive.exists());
    assert!(active.join("image-0.elf").exists());
    assert!(unknown.join("user-file.txt").exists());
    assert!(incomplete.join("image-0.elf").exists());
    drop(lock);
    assert_eq!(
        launch_cache::prune(cache.path(), Duration::ZERO, &AtomicBool::new(false))?.removed,
        1
    );
    assert!(launch_cache::prune(cache.path(), Duration::ZERO, &AtomicBool::new(true)).is_err());
    Ok(())
}

#[test]
fn unfamiliar_markers_and_nested_content_are_retained() -> Result<()> {
    let cache = tempfile::tempdir()?;
    let future = marked(cache.path(), "launch-future")?;
    fs::write(
        future.join("owner.json"),
        br#"{"schemaVersion":2,"kind":"bkpt-launch"}"#,
    )?;
    let nested = marked(cache.path(), "launch-nested")?;
    fs::create_dir(nested.join("image-1.elf"))?;
    fs::write(nested.join("image-1.elf/user.txt"), b"keep")?;
    let result = launch_cache::prune(cache.path(), Duration::ZERO, &AtomicBool::new(false))?;
    assert_eq!(result.removed, 0);
    assert!(future.join("image-0.elf").exists());
    assert!(nested.join("image-1.elf/user.txt").exists());
    Ok(())
}
