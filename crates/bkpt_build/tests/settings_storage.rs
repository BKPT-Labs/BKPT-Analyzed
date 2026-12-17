// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::{
    BuildProject, LocalBindings,
    settings::LocalResolution,
    storage::{SettingsLease, WorkspaceSettings},
};
use serde_json::{Value, json};
use std::fs;

fn paths() -> Result<LocalBindings> {
    Ok(serde_json::from_value(json!({"schemaVersion":1,"projectId":"application"}))?)
}

fn project() -> Result<BuildProject> {
    Ok(serde_json::from_value(
        json!({"schemaVersion":1,"id":"application","label":"Application",
            "processors":[{"id":"cpu","label":"CPU","architecture":"riscv"}],
            "images":[{"key":{"coreRole":"cpu","imageId":"application"},"label":"Firmware"}],
            "configurations":[{"id":"ram","label":"RAM","units":[{"id":"firmware","label":"Firmware","sourceRoot":".","provider":{"id":"cmake","schemaVersion":1,"settings":{}}}],"images":[{"image":{"coreRole":"cpu","imageId":"application"},"unit":"firmware","artifact":"firmware"}]}]
        }),
    )?)
}

#[test]
fn output_folders_are_separate_across_configurations_before_any_build() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut project = project()?;
    let mut release = project.configurations[0].clone();
    release.id = "release".into();
    release.label = "Release".into();
    project.configurations.push(release);
    let output = root.path().join("build");
    let mut local: LocalBindings = serde_json::from_value(json!({
        "schemaVersion":1,"projectId":project.id,"tools":{},
        "buildDirectories":{"ram":{"firmware":output.join("RAM")},"release":{"firmware":output.join("Release")}}
    }))?;
    bkpt_build::service::validate_output_bindings(&project, &local)?;
    for overlapping in [output.clone(), output.join("RAM"), output.join("RAM/nested")] {
        local.build_directories.get_mut("release").expect("Release bindings").insert("firmware".into(), overlapping.display().to_string());
        let error = bkpt_build::service::validate_output_bindings(&project, &local).expect_err("Overlap must be rejected before executing tools").to_string();
        assert!(error.contains("RAM / Firmware") && error.contains("Release / Firmware"), "{error}");
        assert!(!output.exists(), "Validation must not create build directories");
    }
    #[cfg(windows)]
    {
        local.build_directories.get_mut("release").expect("Release bindings").insert("firmware".into(), output.join("ram").display().to_string());
        assert!(bkpt_build::service::validate_output_bindings(&project, &local).is_err());
    }
    Ok(())
}

#[test]
fn debug_only_saves_rebase_without_approving_other_concurrent_settings_edits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let project = project()?;
    let local: LocalBindings = serde_json::from_value(
        json!({"schemaVersion":1,"projectId":project.id,"tools":{},"buildDirectories":{}}),
    )?;
    let saved = bkpt_build::service::save_settings(
        WorkspaceSettings::load(root.path())?,
        &project,
        &local,
        None,
    );
    assert!(saved.error.is_none());
    let path = root.path().join(".bkpt/bkpt.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&path)?)?;
    value["debug"] = json!({"session":{"cores":[],"unknownFutureField":42}});
    fs::write(&path, serde_json::to_vec(&value)?)?;
    assert!(saved.base.verify_unchanged().is_err());
    saved.base.refresh_debug_changes()?;
    let mut changed = project;
    changed.label = "User build draft".into();
    let updated = bkpt_build::service::save_settings(
        saved.base.clone(),
        &changed,
        &local,
        None,
    );
    assert!(updated.error.is_none(), "{:?}", updated.error);
    let actual: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(actual["debug"], value["debug"]);
    assert!(saved.base.refresh_debug_changes().is_err());
    let baseline = updated.base;
    let baseline_bytes = fs::read(&path)?;
    let mut unknown = actual;
    unknown["unknownTopLevel"] = json!(true);
    fs::write(&path, serde_json::to_vec(&unknown)?)?;
    assert!(baseline.refresh_debug_changes().is_err());
    fs::write(&path, baseline_bytes)?;
    let mut concurrent: Value = serde_json::from_slice(&fs::read(&path)?)?;
    concurrent["build"]["future"] = json!(1);
    concurrent["debug"]["session"] = json!({});
    fs::write(&path, serde_json::to_vec(&concurrent)?)?;
    assert!(baseline.refresh_debug_changes().is_err());
    Ok(())
}

#[test]
fn graph_link_preserves_the_build_draft_and_guards_other_settings() -> Result<()> {
    let root = tempfile::tempdir()?;
    let local: LocalBindings = serde_json::from_value(json!({
        "schemaVersion":1,"projectId":"application","tools":{},"buildDirectories":{}
    }))?;
    let mut draft = project()?;
    let save = |base, draft: &BuildProject| {
        bkpt_build::service::save_settings(base, draft, &local, None)
    };
    let initial = save(WorkspaceSettings::load(root.path())?, &draft);
    assert!(initial.error.is_none(), "{:?}", initial.error);
    let path = root.path().join(".bkpt/bkpt.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&path)?)?;
    draft.label = "Unsaved build edit".into();
    doc["system"]["graph"] = json!("graphs/a.system.json");
    fs::write(&path, serde_json::to_vec(&doc)?)?;
    let saved = save(initial.base, &draft);
    assert!(saved.error.is_none(), "{:?}", saved.error);
    let mut doc: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(doc["build"]["project"]["label"], draft.label);
    assert_eq!(doc["system"]["graph"], "graphs/a.system.json");
    doc["system"]["graph"] = json!("graphs/b.system.json");
    doc["system"]["other"] = json!(true);
    fs::write(&path, serde_json::to_vec(&doc)?)?;
    assert!(save(saved.base, &draft).error.is_some());
    Ok(())
}

#[test]
fn save_failure_is_atomic_and_keeps_the_reviewed_base_across_build_time_edits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let project = project()?;
    let local: LocalBindings = serde_json::from_value(
        json!({"schemaVersion":1,"projectId":project.id,"tools":{},"buildDirectories":{}}),
    )?;
    let first = bkpt_build::service::save_settings(
        WorkspaceSettings::load(root.path())?,
        &project,
        &local,
        None,
    );
    assert!(first.error.is_none(), "{:?}", first.error);
    let local_path = root.path().join(".bkpt/bkpt.json");
    let permissions = fs::metadata(&local_path)?.permissions();
    let mut readonly = permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&local_path, readonly)?;
    let mut changed_project = project.clone();
    changed_project.label = "New label".into();
    let mut changed_local = local;
    changed_local.extra.insert("metadata".into(), json!(42));
    let partial = bkpt_build::service::save_settings(
        first.base,
        &changed_project,
        &changed_local,
        None,
    );
    fs::set_permissions(&local_path, permissions)?;
    assert!(partial.error.is_some());
    assert_eq!(
        partial
            .base
            .resolved
            .as_ref()
            .expect("project")
            .project
            .as_ref(),
        Some(&project)
    );
    assert_eq!(partial.base.file.bytes(), Some(fs::read(&local_path)?.as_slice()));
    assert_only_settings_and_locks(local_path.parent().unwrap().parent().unwrap())?;
    let retry = bkpt_build::service::save_settings(
        partial.base,
        &changed_project,
        &changed_local,
        None,
    );
    assert!(retry.error.is_none(), "{:?}", retry.error);
    let path = root.path().join(".bkpt/bkpt.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&path)?)?;
    document["build"]["project"]["label"] = json!("Another window");
    fs::write(&path, serde_json::to_vec(&document)?)?;
    let conflict = bkpt_build::service::save_settings(
        retry.base,
        &changed_project,
        &changed_local,
        None,
    );
    assert!(
        conflict
            .error
            .as_ref()
            .is_some_and(|error| error.contains("Settings changed on disk"))
    );
    let current: Value = serde_json::from_slice(&fs::read(path)?)?;
    assert_eq!(current["build"]["project"]["label"], "Another window");
    Ok(())
}

#[test]
fn save_service_can_retry_after_a_busy_lease_without_discarding_draft() -> Result<()> {
    let root = tempfile::tempdir()?;
    let project = project()?;
    let local: LocalBindings = serde_json::from_value(
        json!({"schemaVersion":1,"projectId":project.id,"tools":{},"buildDirectories":{}}),
    )?;
    let base = WorkspaceSettings::load(root.path())?;
    let lease = SettingsLease::acquire(root.path())?;
    let busy = bkpt_build::service::save_settings(base, &project, &local, None);
    assert!(busy.error.is_some());
    drop(lease);
    let retry =
        bkpt_build::service::save_settings(busy.base, &project, &local, None);
    assert!(retry.error.is_none(), "{:?}", retry.error);
    Ok(())
}

#[test]
fn inspection_is_read_only_and_malformed_local_does_not_hide_project() -> Result<()> {
    let root = tempfile::tempdir()?;
    let empty = WorkspaceSettings::load(root.path())?;
    assert!(!empty.ready());
    assert_eq!(fs::read_dir(root.path())?.count(), 0);
    fs::create_dir(root.path().join(".bkpt"))?;
    let file = root.path().join(".bkpt/bkpt.json");
    for bytes in [b"not json".as_slice(), br#"{"build":{"project":{}}}"#, br#"{"build":false}"#] {
        fs::write(&file, bytes)?;
        let settings = WorkspaceSettings::load(root.path())?;
        assert!(settings.resolved.is_err());
        assert!(!settings.ready());
        assert_eq!(fs::read(&file)?, bytes);
    }
    fs::write(&file, serde_json::to_vec(&json!({"build":{"project":project()?,"local":false}}))?)?;
    let settings = WorkspaceSettings::load(root.path())?;
    assert_eq!(settings.resolved.as_ref().unwrap().project, Some(project()?));
    assert!(!settings.ready());
    assert!(!root.path().join(".bkpt/settings.lock").exists());
    Ok(())
}

fn assert_only_settings_and_locks(root: &std::path::Path) -> Result<()> {
    let mut found = false;
    for item in fs::read_dir(root.join(".bkpt"))? {
        let entry = item?;
        let name = entry.file_name();
        assert!(matches!(name.to_str(), Some("bkpt.json" | "settings.lock" | "build.lock")), "Unexpected file {name:?}");
        found |= name == "bkpt.json";
    }
    assert!(found);
    Ok(())
}

#[test]
fn saves_preserve_other_sections_and_reject_concurrent_changes() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::create_dir(root.path().join(".bkpt"))?;
    let original = br#"{"debug":{"session":{"keep":true}},"build":{"customEnabled":true},"extension":{"keep":42}}"#;
    let path = root.path().join(".bkpt/bkpt.json");
    fs::write(&path, original)?;
    let settings = WorkspaceSettings::load(root.path())?;
    settings.save_build(&project()?, &paths()?, None)?;
    assert_only_settings_and_locks(root.path())?;
    let saved: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(saved["debug"]["session"]["keep"], true);
    assert_eq!(saved["build"]["customEnabled"], true);
    assert_eq!(saved["extension"]["keep"], 42);
    assert!(settings.save_build(&project()?, &paths()?, None).is_err());
    let settings = WorkspaceSettings::load(root.path())?;
    let lease = SettingsLease::acquire(root.path())?;
    assert!(settings.save_build(&project()?, &paths()?, None).is_err());
    drop(lease);
    assert_eq!(settings.file.bytes(), Some(fs::read(&path)?.as_slice()));
    let mut concurrent = saved;
    concurrent["build"]["local"]["extra"] = json!(true);
    fs::write(&path, serde_json::to_vec(&concurrent)?)?;
    assert!(settings.save_build(&project()?, &paths()?, None).is_err());
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(path)?)?, concurrent);
    Ok(())
}

#[test]
fn future_machine_record_requires_review_before_replacement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let initial = WorkspaceSettings::load(root.path())?;
    initial.save_build(&project()?, &paths()?, None)?;
    let future = json!({"schemaVersion":99,"futureMachineData":{"unknown":true}});
    let original = serde_json::to_vec(&json!({"build":{"project":project()?,"local":future},"debug":{"keep":true}}))?;
    fs::write(root.path().join(".bkpt/bkpt.json"), &original)?;
    let settings = WorkspaceSettings::load(root.path())?;
    let LocalResolution::NeedsReconciliation { raw: Some(raw), .. } =
        &settings.resolved.as_ref().expect("project").local
    else {
        panic!("expected future local record")
    };
    let local: LocalBindings = serde_json::from_value(
        json!({"schemaVersion":1,"projectId":"application","tools":{"cmake":std::env::current_exe()?}}),
    )?;
    assert!(
        settings
            .save_build(&project()?, &local, None)
            .is_err()
    );
    assert_eq!(fs::read(root.path().join(".bkpt/bkpt.json"))?, original);
    settings.save_build(&project()?, &local, Some(raw))?;
    assert_only_settings_and_locks(root.path())?;
    assert!(WorkspaceSettings::load(root.path())?.ready());
    let current: Value = serde_json::from_slice(&fs::read(root.path().join(".bkpt/bkpt.json"))?)?;
    assert_eq!(current["debug"]["keep"], true);
    assert!(current["build"]["local"].get("hostId").is_none());
    Ok(())
}

#[test]
fn readonly_and_linked_settings_are_not_replaced_and_saves_leave_no_copies() -> Result<()> {
    let root = tempfile::tempdir()?;
    let initial = WorkspaceSettings::load(root.path())?;
    initial.save_build(&project()?, &paths()?, None)?;
    let path = root.path().join(".bkpt/bkpt.json");
    let original = fs::read(&path)?;
    let writable = fs::metadata(&path)?.permissions();
    let mut readonly = writable.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly)?;
    let settings = WorkspaceSettings::load(root.path())?;
    let result = settings.save_build(&project()?, &paths()?, None);
    fs::set_permissions(&path, writable)?;
    assert!(result.is_err());
    assert_eq!(fs::read(&path)?, original);
    let linked = root.path().join("original-link.json");
    fs::hard_link(&path, &linked)?;
    assert!(WorkspaceSettings::load(root.path()).is_err());
    assert_eq!(fs::read(&linked)?, original);
    fs::remove_file(linked)?;
    for index in 0..35 {
        let mut project = project()?;
        project.label = format!("Saved {index}");
        WorkspaceSettings::load(root.path())?
            .save_build(&project, &paths()?, None)?;
    }
    assert_only_settings_and_locks(root.path())?;
    Ok(())
}

#[test]
fn atomic_save_checks_project_identity_and_rejects_oversized_files() -> Result<()> {
    let root = tempfile::tempdir()?;
    let loaded = WorkspaceSettings::load(root.path())?;
    let mut wrong = paths()?;
    wrong.project_id = "other".into();
    assert!(loaded.save_build(&project()?, &wrong, None).is_err());
    assert!(!root.path().join(".bkpt/bkpt.json").exists());
    loaded.save_build(&project()?, &paths()?, None)?;
    let file = root.path().join(".bkpt/bkpt.json");
    let loaded = WorkspaceSettings::load(root.path())?;
    let bytes = vec![b' '; 1024 * 1024 + 1];
    fs::write(&file, &bytes)?;
    assert!(WorkspaceSettings::load(root.path()).is_err());
    assert!(loaded.save_build(&project()?, &paths()?, None).is_err());
    assert_eq!(fs::read(file)?, bytes);
    Ok(())
}

#[test]
fn overlapping_writers_wait_for_short_owned_save() -> Result<()> {
    let root = tempfile::tempdir()?;
    let lease = SettingsLease::acquire(root.path())?;
    let path = root.path().to_owned();
    let pending = std::thread::spawn(move || SettingsLease::acquire(&path));
    std::thread::sleep(std::time::Duration::from_millis(100));
    drop(lease);
    pending.join().expect("writer")?;
    Ok(())
}

#[test]
fn reset_only_removes_setup_and_leaves_no_copies() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let folder = root.path().join(".bkpt");
    std::fs::create_dir(&folder)?;
    let file = folder.join("bkpt.json");
    let original = br#"{"build":{"project":{},"local":{}},"debug":{"session":{},"sessionLocal":{},"tools":{"paths":{"armGdb":"old"}},"other":1},"system":{"graph":"keep"},"custom":true}"#;
    fs::write(&file, original)?;
    let settings = WorkspaceSettings::load(root.path())?;
    settings.reset_setup()?;
    assert_only_settings_and_locks(root.path())?;
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(file)?)?,
        json!({"debug":{"other":1},"system":{"graph":"keep"},"custom":true}));
    Ok(())
}

#[test]
fn reset_rejects_a_debug_only_save_after_confirmation_started() -> Result<()> {
    let root = tempfile::tempdir()?;
    let folder = root.path().join(".bkpt");
    fs::create_dir(&folder)?;
    let file = folder.join("bkpt.json");
    fs::write(&file, br#"{"debug":{"session":{}}}"#)?;
    let snapshot = WorkspaceSettings::load(root.path())?;
    let newer = br#"{"debug":{"session":{},"sessionLocal":{"serial":"changed"}}}"#;
    fs::write(&file, newer)?;
    assert!(snapshot.reset_setup().is_err());
    assert_eq!(fs::read(file)?, newer);
    Ok(())
}

#[test]
fn obsolete_files_are_never_read_replaced_or_reset() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::create_dir(root.path().join(".bkpt"))?;
    fs::create_dir(root.path().join(".va"))?;
    let ignored = [".va/settings.json", ".bkpt/settings.local.json", ".bkpt/settings.json", ".bkpt/settings.local.win.json"];
    for path in ignored { fs::write(root.path().join(path), b"malformed")?; }
    let base = WorkspaceSettings::load(root.path())?;
    assert!(base.resolved.as_ref().unwrap().project.is_none());
    base.save_build(&project()?, &paths()?, None)?;
    let current = WorkspaceSettings::load(root.path())?;
    assert!(current.ready());
    for path in ignored {
        let file = bkpt_build::storage::FileSnapshot::read(root.path().join(path))?;
        let lease = SettingsLease::acquire(root.path())?;
        assert!(lease.replace(&file, b"{}").is_err());
    }
    current.reset_setup()?;
    for path in ignored { assert_eq!(fs::read(root.path().join(path))?, b"malformed"); }
    Ok(())
}

#[test]
fn resetting_an_empty_settings_file_is_a_no_op() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path().join("project");
    fs::create_dir_all(root.join(".bkpt"))?;
    let file = root.join(".bkpt/bkpt.json");
    fs::write(&file, b"")?;
    let workspace = WorkspaceSettings::load(&root)?;
    workspace.reset_setup()?;
    assert_only_settings_and_locks(&root)?;
    assert_eq!(fs::read(&file)?, b"");
    Ok(())
}

#[test]
fn a_second_name_for_the_settings_lock_blocks_saves() -> Result<()> {
    let root = tempfile::tempdir()?;
    let directory = root.path().join(".bkpt");
    fs::create_dir(&directory)?;
    let other = root.path().join("other");
    fs::write(&other, b"untouched")?;
    fs::hard_link(&other, directory.join("settings.lock"))?;
    assert!(SettingsLease::acquire(root.path()).is_err());
    assert_eq!(fs::read(&other)?, b"untouched");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires BKPT_TEST_NTFS_DIR on a writable ntfs-3g volume"]
fn ntfs_short_names_allow_locked_edits_but_real_links_are_rejected() -> Result<()> {
    use rustix::fs::{XattrFlags, setxattr};
    use std::os::unix::fs::MetadataExt;

    let root = tempfile::tempdir_in(std::env::var("BKPT_TEST_NTFS_DIR")?)?;
    let directory = root.path().join(".bkpt");
    fs::create_dir(&directory)?;
    let settings = directory.join("bkpt.json");
    let lock = directory.join("settings.lock");
    for (path, short) in [(&settings, "BKPT~1.JSO"), (&lock, "SETTIN~1.LOC")] {
        let second = directory.join(short);
        fs::write(&second, b"{}")?;
        setxattr(&second, "system.ntfs_dos_name", short.as_bytes(), XattrFlags::empty())?;
        assert_eq!(fs::metadata(&second)?.nlink(), 1);
        fs::hard_link(&second, path)?;
        assert_eq!(fs::metadata(path)?.nlink(), 2);
        if path == &settings {
            assert!(WorkspaceSettings::load(root.path()).is_err());
        } else {
            assert!(SettingsLease::acquire(root.path()).is_err());
        }
        fs::remove_file(path)?;
        fs::remove_file(&second)?;
        fs::write(path, b"{}")?;
        setxattr(path, "system.ntfs_dos_name", short.as_bytes(), XattrFlags::empty())?;
        assert_eq!(fs::metadata(path)?.nlink(), 2);
        assert_eq!(fs::metadata(path)?.ino(), fs::metadata(directory.join(short))?.ino());
    }
    let initial = WorkspaceSettings::load(root.path())?;
    let extra = root.path().join("extra");
    fs::hard_link(&settings, &extra)?;
    assert!(WorkspaceSettings::load(root.path()).is_err());
    assert!(initial.save_build(&project()?, &paths()?, None).is_err());
    assert_eq!(fs::read(&extra)?, b"{}");
    fs::remove_file(&extra)?;
    initial.save_build(&project()?, &paths()?, None)?;
    let saved = WorkspaceSettings::load(root.path())?;
    assert!(saved.ready());
    let build_lock = directory.join("build.lock");
    fs::write(&build_lock, b"")?;
    fs::hard_link(&build_lock, &extra)?;
    assert!(saved.reset_setup().is_err());
    fs::remove_file(&extra)?;
    setxattr(&build_lock, "system.ntfs_dos_name", b"BUILD~1.LOC", XattrFlags::empty())?;
    saved.reset_setup()?;
    fs::hard_link(&lock, &extra)?;
    assert!(SettingsLease::acquire(root.path()).is_err());
    Ok(())
}
