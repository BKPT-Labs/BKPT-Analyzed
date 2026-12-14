// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::stage::{Limits, Manifest, MetadataPolicy, Stage};
use std::{fs, sync::atomic::AtomicBool};

#[test]
fn project_local_staging_requires_exclusion_and_does_not_copy_itself() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("project");
    let output = root.join("build/win/Debug");
    fs::create_dir_all(&output)?;
    fs::write(
        root.join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n",
    )?;
    let cancel = AtomicBool::new(false);
    let unexcluded = Manifest::read(&root, &[], Limits::default(), &cancel)?;
    assert!(
        Stage::create(
            unexcluded,
            &output.join("bad"),
            MetadataPolicy::FilesOnly,
            &cancel
        )
        .is_err()
    );
    assert!(!output.join("bad").exists());
    let manifest = Manifest::read(
        &root,
        &["build/win/Debug".into()],
        Limits::default(),
        &cancel,
    )?;
    let stage = Stage::create(
        manifest,
        &output.join("first"),
        MetadataPolicy::FilesOnly,
        &cancel,
    )?;
    assert!(stage.tree.join("main.c").is_file());
    assert!(!stage.tree.join("build/win/Debug").exists());
    stage.verify_original(&cancel)?;
    fs::write(output.join("generated.bin"), b"firmware")?;
    stage.verify_original(&cancel)?;
    fs::write(root.join("main.c"), "changed source")?;
    assert!(stage.verify_original(&cancel).is_err());
    Ok(())
}

#[test]
fn staging_preserves_parent_links_and_reports_only_copy_mutations() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let original = temp.path().join("original");
    let cache = temp.path().join("cache");
    fs::create_dir_all(original.join("CM7/.settings"))?;
    fs::create_dir_all(original.join("Common"))?;
    fs::create_dir_all(original.join("CM7/Debug"))?;
    fs::create_dir(&cache)?;
    fs::write(original.join("Common/empty.h"), "")?;
    fs::write(original.join("CM7/Debug/old.elf"), "old")?;
    fs::write(
        original.join("CM7/.settings/language.settings.xml"),
        "<settings/>",
    )?;
    fs::write(
        original.join("CM7/.project"),
        "<projectDescription><linkedResources><link><locationURI>PARENT-1-PROJECT_LOC/Common</locationURI></link></linkedResources></projectDescription>",
    )?;
    let cancel = AtomicBool::new(false);
    let manifest = Manifest::read(&original, &["CM7/Debug".into()], Limits::default(), &cancel)?;
    manifest.validate_eclipse_links()?;
    let stage = Stage::create(
        manifest.clone(),
        &cache.join("unique"),
        MetadataPolicy::Eclipse,
        &cancel,
    )?;
    assert!(!stage.tree.join("CM7/Debug/old.elf").exists());
    assert!(stage.tree.join("Common/empty.h").is_file());
    assert!(stage.changes(&cancel)?.files.is_empty());
    fs::write(
        stage.tree.join("CM7/.settings/language.settings.xml"),
        "<settings changed='yes'/>",
    )?;
    let changes = stage.changes(&cancel)?;
    assert!(changes.complete);
    assert_eq!(changes.files.len(), 1);
    assert_eq!(changes.files[0].path, "CM7/.settings/language.settings.xml");
    manifest.verify(&cancel)?;
    assert!(
        Stage::create(
            manifest.clone(),
            &cache.join("unique"),
            MetadataPolicy::Eclipse,
            &cancel
        )
        .is_err()
    );
    fs::write(original.join("Common/added.h"), "new")?;
    assert!(manifest.verify(&cancel).is_err());
    assert!(
        Stage::create(
            manifest,
            &cache.join("next"),
            MetadataPolicy::Eclipse,
            &cancel
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn completion_freshness_and_eclipse_validation_are_bound_to_copied_bytes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("source");
    let cache = temp.path().join("cache");
    fs::create_dir_all(root.join("core"))?;
    fs::create_dir_all(root.join("Common Files"))?;
    fs::create_dir(&cache)?;
    fs::write(
        root.join("Common Files/main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n",
    )?;
    let project = root.join("core/.project");
    fs::write(
        &project,
        "<projectDescription><linkedResources><link><locationURI> virtual:/virtual </locationURI></link><link><locationURI>PARENT-1-PROJECT_LOC/Common%20Files</locationURI></link><link><locationURI>PARENT-1-PROJECT_LOC</locationURI></link></linkedResources></projectDescription>",
    )?;
    let cancel = AtomicBool::new(false);
    let manifest = Manifest::read(&root, &[], Limits::default(), &cancel)?;
    manifest.validate_eclipse_links()?;
    let stage = Stage::create(
        manifest.clone(),
        &cache.join("good"),
        MetadataPolicy::Eclipse,
        &cancel,
    )?;
    stage.verify_original(&cancel)?;
    assert_eq!(
        fs::metadata(root.join("Common Files/main.c"))?.modified()?,
        fs::metadata(stage.tree.join("Common Files/main.c"))?.modified()?
    );
    fs::write(stage.directory.join("complete.json"), "{}")?;
    assert!(stage.verify_original(&cancel).is_err());
    fs::write(
        &project,
        "<projectDescription><linkedResources><link><locationURI>PARENT-1-PROJECT_LOC/%2e%2e/outside</locationURI></link></linkedResources></projectDescription>",
    )?;
    assert!(
        manifest
            .validate_eclipse_links()
            .unwrap_err()
            .to_string()
            .contains("changed after inspection")
    );
    let changed = Manifest::read(&root, &[], Limits::default(), &cancel)?;
    assert!(
        Stage::create(
            changed,
            &cache.join("invalid"),
            MetadataPolicy::Eclipse,
            &cancel
        )
        .is_err()
    );
    assert!(!cache.join("invalid/complete.json").exists());
    assert!(
        Stage::create(
            manifest,
            &cache.join("cancelled"),
            MetadataPolicy::Eclipse,
            &AtomicBool::new(true)
        )
        .is_err()
    );
    assert!(!cache.join("cancelled").exists());
    Ok(())
}

#[test]
fn excluded_metadata_and_output_limits_have_explicit_results() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("source");
    let cache = temp.path().join("cache");
    fs::create_dir_all(root.join("nested/.bkpt"))?;
    fs::create_dir_all(root.join("nested/.metadata"))?;
    fs::create_dir_all(root.join("nested/.git"))?;
    fs::create_dir_all(root.join("build"))?;
    fs::create_dir(&cache)?;
    for file in [
        "nested/.bkpt/private",
        "nested/.metadata/lock",
        "nested/.git/config",
        "build/old.elf",
    ] {
        fs::write(root.join(file), "excluded")?;
    }
    fs::write(root.join("source.c"), "source")?;
    let cancel = AtomicBool::new(false);
    let excluded = if cfg!(windows) || cfg!(target_os = "macos") {
        "BUILD"
    } else {
        "build"
    };
    let manifest = Manifest::read(
        &root,
        &[excluded.into()],
        Limits {
            file_bytes: 16,
            ..Limits::default()
        },
        &cancel,
    )?;
    assert_eq!(manifest.entries().len(), 2);
    let stage = Stage::create(
        manifest,
        &cache.join("one"),
        MetadataPolicy::FilesOnly,
        &cancel,
    )?;
    fs::remove_file(stage.tree.join("source.c"))?;
    let changes = stage.changes(&cancel)?;
    assert!(changes.complete);
    assert_eq!(changes.files.len(), 1);
    assert!(changes.files[0].after.is_none());
    fs::write(stage.tree.join("unexpected-large-output"), [0; 17])?;
    let changes = stage.changes(&cancel)?;
    assert!(!changes.complete);
    assert!(!changes.issues.is_empty());
    stage.verify_original(&cancel)?;
    Ok(())
}

#[test]
fn limits_cancellation_overlap_and_escaping_eclipse_links_fail_closed() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("source");
    fs::create_dir_all(root.join("core"))?;
    fs::write(
        root.join("core/main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n",
    )?;
    let cancel = AtomicBool::new(false);
    assert!(
        Manifest::read(
            &root,
            &[],
            Limits {
                entries: 1,
                ..Limits::default()
            },
            &cancel
        )
        .is_err()
    );
    assert!(
        Manifest::read(
            &root,
            &[],
            Limits {
                bytes: 1,
                ..Limits::default()
            },
            &cancel
        )
        .is_err()
    );
    assert!(
        Manifest::read(
            &root,
            &[],
            Limits {
                file_bytes: 1,
                ..Limits::default()
            },
            &cancel
        )
        .is_err()
    );
    assert!(Manifest::read(&root, &[], Limits::default(), &AtomicBool::new(true)).is_err());
    let manifest = Manifest::read(&root, &[], Limits::default(), &cancel)?;
    assert!(
        Stage::create(
            manifest,
            &root.join("stage"),
            MetadataPolicy::Eclipse,
            &cancel
        )
        .is_err()
    );
    for link in [
        "PARENT-2-PROJECT_LOC/outside",
        "PROJECT_LOC/../outside",
        "file:/somewhere",
        "VARIABLE/path",
        "PARENT-1-PROJECT_LOC/missing",
    ] {
        fs::write(
            root.join("core/.project"),
            format!(
                "<projectDescription><linkedResources><link><locationURI>{link}</locationURI></link></linkedResources></projectDescription>"
            ),
        )?;
        assert!(
            Manifest::read(&root, &[], Limits::default(), &cancel)?
                .validate_eclipse_links()
                .is_err(),
            "{link}"
        );
    }
    fs::write(
        root.join("core/.project"),
        "<projectDescription><linkedResources><link><location>/outside</location></link></linkedResources></projectDescription>",
    )?;
    assert!(
        Manifest::read(&root, &[], Limits::default(), &cancel)?
            .validate_eclipse_links()
            .is_err()
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn unix_backslashes_cannot_alias_portable_paths() -> Result<()> {
    let temp = tempfile::tempdir()?;
    fs::create_dir(temp.path().join("a"))?;
    fs::write(temp.path().join("a/b"), "real")?;
    fs::write(temp.path().join("a\\b"), "alias")?;
    let error =
        Manifest::read(temp.path(), &[], Limits::default(), &AtomicBool::new(false)).unwrap_err();
    assert!(format!("{error:#}").contains("normalized portable components"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn executable_permissions_survive_and_source_symlinks_are_rejected() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("source");
    let cache = temp.path().join("cache");
    fs::create_dir_all(root.join("scripts"))?;
    fs::create_dir(&cache)?;
    fs::write(
        root.join("scripts/build.sh"),
        "#!/bin/sh\n# SPDX-License-Identifier: GPL-3.0-or-later\nexit 0\n",
    )?;
    fs::set_permissions(root.join("scripts"), fs::Permissions::from_mode(0o750))?;
    fs::set_permissions(
        root.join("scripts/build.sh"),
        fs::Permissions::from_mode(0o750),
    )?;
    let cancel = AtomicBool::new(false);
    let manifest = Manifest::read(&root, &[], Limits::default(), &cancel)?;
    let stage = Stage::create(
        manifest,
        &cache.join("one"),
        MetadataPolicy::Eclipse,
        &cancel,
    )?;
    assert_eq!(
        fs::metadata(stage.tree.join("scripts/build.sh"))?
            .permissions()
            .mode()
            & 0o777,
        0o750
    );
    symlink(temp.path(), root.join("escape"))?;
    assert!(Manifest::read(&root, &[], Limits::default(), &cancel).is_err());
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn windows_junctions_are_rejected_before_copying() -> Result<()> {
    use std::os::windows::process::CommandExt;
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("source");
    fs::create_dir(&root)?;
    let junction = root.join("escape");
    let mut command = tokio::process::Command::new("cmd.exe");
    command.as_std_mut().creation_flags(0x08000000);
    command.kill_on_drop(true);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        command
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&junction)
            .arg(temp.path())
            .output(),
    )
    .await??;
    assert!(result.status.success());
    let inspected = Manifest::read(&root, &[], Limits::default(), &AtomicBool::new(false));
    fs::remove_dir(junction)?;
    assert!(inspected.is_err());
    Ok(())
}
