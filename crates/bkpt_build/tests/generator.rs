// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::generator::{Provider, Request, Runner};
use std::{fs, path::Path, sync::Arc};

fn runner() -> Runner {
    Runner {
        worker: env!("CARGO_BIN_EXE_bkpt-build-worker").into(),
        cancelled: Arc::default(),
    }
}
fn sample(folder: &Path) -> Result<Request> {
    let pack = folder.join("pack template");
    fs::create_dir_all(pack.join("src"))?;
    let solution = pack.join("blink.csolution.yml");
    fs::write(
        &solution,
        "solution:\n  projects:\n    - project: blink.cproject.yml\n",
    )?;
    fs::write(pack.join("blink.cproject.yml"), "project:\n  groups: []\n")?;
    fs::write(pack.join("src/main.c"), "int main(void) { return 0; }")?;
    Ok(Request {
        provider: Provider::Cmsis,
        parent: folder.into(),
        name: "telemetry".into(),
        executable: String::new(),
        target: solution.display().to_string(),
        arguments: String::new(),
        tasks: true,
    })
}
#[test]
fn review_does_not_write_and_preserves_pack_references() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut request = sample(tmp.path())?;
    let plan = runner().review(request.clone())?;
    assert!(!tmp.path().join("telemetry").exists());
    let folder = runner().create(plan)?;
    assert_eq!(
        fs::read(folder.join("blink.csolution.yml"))?,
        fs::read(&request.target)?
    );
    assert!(folder.join("src/main.c").is_file());
    assert!(!folder.join(".zed").exists());
    let tasks: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.join(".bkpt/tasks.json"))?)?;
    assert_eq!(
        tasks,
        serde_json::json!([{"label":"Build firmware","command":"cbuild","args":["blink.csolution.yml"]}])
    );
    request.tasks = false;
    request.name = "plain".into();
    let plain = runner().create(runner().review(request)?)?;
    assert!(!plain.join(".bkpt").exists());
    Ok(())
}
#[test]
fn refuses_changed_template_invalid_paths_and_competing_creates() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut request = sample(tmp.path())?;
    let mut nested = request.clone();
    nested.parent = tmp.path().join("pack template");
    assert!(runner().review(nested).is_err());
    for invalid in ["", ".", "..", "../escape", "a/b", "a\\b", "/abs"] {
        request.name = invalid.into();
        assert!(runner().review(request.clone()).is_err());
    }
    request.name = "telemetry".into();
    let plan = runner().review(request.clone())?;
    let folder = tmp.path().join("telemetry");
    let competing = runner().review(request.clone())?;
    fs::create_dir(&folder)?;
    assert!(runner().create(competing).is_err());
    assert!(folder.is_dir(), "An empty competing directory must survive");
    fs::write(folder.join("keep"), "mine")?;
    assert!(runner().create(plan).is_err());
    assert!(runner().review(request.clone()).is_err());
    assert_eq!(fs::read_to_string(folder.join("keep"))?, "mine");
    request.name = "later".into();
    let plan = runner().review(request.clone())?;
    fs::write(request.target, "changed")?;
    assert!(runner().create(plan).is_err());
    assert!(!tmp.path().join("later/.bkpt/tasks.json").exists());
    Ok(())
}
#[cfg(unix)]
fn fixture(req: &mut Request, body: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let file = req.parent.join("generator");
    fs::write(&file, format!("#!/bin/sh\nset -eu\n{body}\n"))?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
    req.executable = file.display().to_string();
    Ok(())
}
#[cfg(unix)]
#[test]
fn cube_checks_the_command_inventory_and_exports_only_when_supported() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut req = sample(tmp.path())?;
    req.parent = tmp.path().join("new projects");
    fs::create_dir(&req.parent)?;
    req.provider = Provider::Cube;
    req.target = "test-board".into();
    req.arguments = ".debug+test-board".into();
    fixture(
        &mut req,
        "test \"$1\" = --list; echo 'cmake cmake@4'; echo 'mx-other other'",
    )?;
    let err = runner().review(req.clone()).unwrap_err();
    assert!(err.to_string().contains("mx bundle"), "{err:#}");
    assert!(!req.parent.join(&req.name).exists());
    fixture(&mut req, "echo 'mx generator'")?;
    assert!(runner().review(req.clone())?.tasks.is_none());
    fixture(
        &mut req,
        r#"case "$1" in
    --list) printf '  mx tool\n  cmake tool\n';;
    mx) case "$3" in
      create-from-board) test "$5" = test-board; touch "$7/$9.ioc2";;
      generate) test -f "$5"; test "$9" = '.debug+test-board'; mkdir "${13}"; touch "${13}/CMakeLists.txt";;
      *) exit 2;; esac;;
    *) exit 3;; esac"#,
    )?;
    let plan = runner().review(req)?;
    assert!(plan.summary.contains("create-from-board"));
    let created = runner().create(plan)?;
    assert!(created.join("telemetry.ioc2").is_file());
    assert!(created.join("firmware/CMakeLists.txt").is_file());
    let tasks = fs::read_to_string(created.join(".bkpt/tasks.json"))?;
    assert!(tasks.contains("--build") && !tasks.contains(tmp.path().to_str().unwrap_or("missing")));
    Ok(())
}
#[cfg(unix)]
#[test]
fn esp_target_runs_only_inside_new_folder_and_custom_preserves_generated_tasks() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut req = sample(tmp.path())?;
    fixture(
        &mut req,
        r#"case "$1" in
    create-project) mkdir "$2"; touch "$2/CMakeLists.txt";;
    set-target) test -f CMakeLists.txt; echo "$2" > sdkconfig;;
    custom) mkdir -p "$2/.bkpt"; echo "$3" > "$2/.bkpt/tasks.json";;
    *) exit 2;; esac"#,
    )?;
    req.provider = Provider::EspIdf;
    req.target = "my-riscv".into();
    let created = runner().create(runner().review(req.clone())?)?;
    assert_eq!(fs::read_to_string(created.join("sdkconfig"))?, "my-riscv\n");
    assert!(!tmp.path().join("sdkconfig").exists());
    req.name = "custom".into();
    req.provider = Provider::Custom;
    req.target = "custom {name} 'original tasks'".into();
    req.arguments = "build".into();
    assert!(runner().create(runner().review(req)?).is_err());
    assert_eq!(
        fs::read_to_string(tmp.path().join("custom/.bkpt/tasks.json"))?,
        "original tasks\n"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn installed_pack_stays_read_only_but_project_is_editable() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir()?;
    let request = sample(tmp.path())?;
    fs::set_permissions(&request.target, fs::Permissions::from_mode(0o444))?;
    let folder = runner().create(runner().review(request.clone())?)?;
    assert!(fs::metadata(&request.target)?.permissions().readonly());
    assert!(
        !fs::metadata(folder.join("blink.csolution.yml"))?
            .permissions()
            .readonly()
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn cube_rechecks_parent_settings_before_create() -> Result<()> {
    assert_ne!(Provider::Cube.key(), "cube");
    let tmp = tempfile::tempdir()?;
    let mut req = sample(tmp.path())?;
    req.provider = Provider::Cube;
    req.target = "test-board".into();
    req.arguments = ".debug+test-board".into();
    fixture(&mut req, "test \"$1\" = --list; echo 'mx generator'")?;
    let plan = runner().review(req.clone())?;
    let metadata = tmp.path().join(".settings");
    fs::create_dir(&metadata)?;
    fs::write(metadata.join("bundles.store.json"), "{}")?;
    assert!(
        runner()
            .create(plan)
            .unwrap_err()
            .to_string()
            .contains("ancestor")
    );
    assert!(
        runner()
            .review(req)
            .unwrap_err()
            .to_string()
            .contains("ancestor")
    );
    assert!(!tmp.path().join("telemetry").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn custom_cli_keeps_native_task_quoting_and_generator_arguments_separate() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut req = sample(tmp.path())?;
    fixture(&mut req, "mkdir \"$1\"; printf '%s' \"$2\" > \"$1/source\"")?;
    req.provider = Provider::Custom;
    req.target = r#"{name} "Rev A""#.into();
    req.arguments = r#"build --board "Rev A" "A&B" {name}"#.into();
    let folder = runner().create(runner().review(req)?)?;
    assert_eq!(fs::read_to_string(folder.join("source"))?, "Rev A");
    let tasks: serde_json::Value =
        serde_json::from_slice(&fs::read(folder.join(".bkpt/tasks.json"))?)?;
    assert_eq!(
        tasks[0]["args"][0],
        r#"build --board "Rev A" "A&B" telemetry"#
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn empty_failed_project_can_be_retried_without_removing_partial_output() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut request = sample(tmp.path())?;
    request.provider = Provider::Custom;
    request.tasks = false;
    request.target = "create {name}".into();
    fixture(&mut request, "exit 1")?;
    let failure = runner()
        .create(runner().review(request.clone())?)
        .unwrap_err();
    assert!(failure.to_string().contains("retry with the same name"));
    assert!(!tmp.path().join(&request.name).exists());
    fixture(&mut request, "mkdir \"$2\"; echo ok > \"$2/file\"")?;
    let created = runner().create(runner().review(request)?)?;
    assert_eq!(fs::read_to_string(created.join("file"))?, "ok\n");
    Ok(())
}
