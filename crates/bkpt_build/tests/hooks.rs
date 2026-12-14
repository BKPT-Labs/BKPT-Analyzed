// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, ensure};
use bkpt_build::{
    BuildProject, LocalBindings,
    cmake_driver::Operation,
    execution::OutputBuffer,
    hooks::{Hook, Phase},
    service,
    storage::WorkspaceSettings,
};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

fn operation() -> Result<Operation> {
    Ok(Operation {
        worker: PathBuf::from(env!("CARGO_BIN_EXE_bkpt-build-worker")),
        cancelled: Arc::new(AtomicBool::new(false)),
        source_changed: Arc::new(AtomicBool::new(false)),
        output: Arc::new(Mutex::new(OutputBuffer::new(1024 * 1024)?)),
        timeout: Duration::from_secs(30),
    })
}

fn hook(phase: Phase) -> Result<Hook> {
    Ok(serde_json::from_value(
        json!({"id":"script","label":"Script","phase":phase,"tool":"cmake"}),
    )?)
}

#[test]
fn hooks_require_new_schema_and_reject_ambiguous_commands_and_outputs() -> Result<()> {
    let mut project = service::new_cmake_project("Hooks", "mixed")?;
    project.configurations[0].units[0]
        .hooks
        .push(hook(Phase::BeforeConfigure)?);
    assert!(project.validate().is_err());
    project.schema_version = 2;
    project.validate()?;
    let legacy = service::new_cmake_project("Legacy", "arm")?;
    assert!(!serde_json::to_string(&legacy)?.contains("hooks"));
    for value in [
        json!({"timeoutSeconds":0}),
        json!({"tool":"C:/tool.exe"}),
        json!({"arguments":["${unknown}"]}),
        json!({"arguments":["${artifact}"]}),
        json!({"arguments":["${buildDir"]}),
        json!({"environment":{"Path":"bad"}}),
        json!({"environment":{"NAME":"a","name":"b"}}),
        json!({"outputs":["../outside.c"]}),
        json!({"outputs":["${buildDir}/../outside.c"]}),
        json!({"outputs":[".bkpt/bkpt.json"]}),
        json!({"outputs":["${buildDir}/.cmake/query.json"]}),
        json!({"required":false,"outputs":["generated.c"]}),
        json!({"phase":"afterBuild","outputs":["source.c"]}),
        json!({"replacesImage":"${buildDir}/signed.elf"}),
    ] {
        let mut raw = serde_json::to_value(hook(Phase::BeforeConfigure)?)?;
        raw.as_object_mut()
            .context("hook")?
            .extend(value.as_object().context("patch")?.clone());
        let result = serde_json::from_value::<Hook>(raw.clone())?;
        assert!(result.validate().is_err(), "{raw}");
    }
    let mut raw = serde_json::to_value(hook(Phase::BeforeConfigure)?)?;
    raw["timeotSeconds"] = json!(10);
    assert!(serde_json::from_value::<Hook>(raw).is_err());
    Ok(())
}

struct Fixture {
    _temporary: tempfile::TempDir,
    source: PathBuf,
    build: PathBuf,
    project: BuildProject,
    local: LocalBindings,
}
impl Fixture {
    fn new() -> Result<Self> {
        let temporary = tempfile::Builder::new()
            .prefix("BKPT hook space ")
            .tempdir()?;
        let source = temporary.path().join("source");
        let build = temporary.path().join("build");
        fs::create_dir(&source)?;
        fs::write(
            source.join("generate.cmake"),
            "# SPDX-License-Identifier: GPL-3.0-or-later\nfile(WRITE \"${ROOT}/generated.h\" \"// SPDX-License-Identifier: GPL-3.0-or-later\\n#define GENERATED 42\\n\")\nfile(WRITE \"${ROOT}/generated.c\" \"// SPDX-License-Identifier: GPL-3.0-or-later\\n#include \\\"generated.h\\\"\\nint main(void) { return GENERATED; }\\n\")\n",
        )?;
        fs::write(
            source.join("sign.cmake"),
            "# SPDX-License-Identifier: GPL-3.0-or-later\nfile(READ \"${INPUT}\" content HEX)\nfile(COPY_FILE \"${INPUT}\" \"${OUTPUT}\")\nfile(APPEND \"${OUTPUT}\" signed)\n",
        )?;
        let mut project = service::new_cmake_project("Hook fixture", "arm")?;
        project.schema_version = 2;
        let unit = &mut project.configurations[0].units[0];
        unit.provider = serde_json::from_value(
            json!({"id":"native-cmake","schemaVersion":1,"settings":{"cmake":{"generator":"Ninja","cacheVariables":{"CMAKE_SYSTEM_NAME":"Generic","CMAKE_TRY_COMPILE_TARGET_TYPE":"STATIC_LIBRARY"}},"targets":[{"name":"app","kind":"executable","sources":{"files":["generated.c"]},"linkOptions":[["-nostdlib","-Wl,-e,main"]],"artifactSuffix":".elf"}]}}),
        )?;
        unit.hooks = serde_json::from_value(json!([
            {"id":"generate","label":"Generate","phase":"beforeConfigure","tool":"cmake","arguments":["-DROOT=${projectDir}","-P","${sourceDir}/generate.cmake"],"inputs":["generate.cmake"],"outputs":["generated.c","generated.h"]},
            {"id":"sign","label":"Sign copy","phase":"afterBuild","tool":"cmake","arguments":["-DINPUT=${artifact}","-DOUTPUT=${buildDir}/signed.elf","-P","${sourceDir}/sign.cmake"],"inputs":["sign.cmake","generated.h"],"image":project.images[0].key,"outputs":["${buildDir}/signed.elf"],"replacesImage":"${buildDir}/signed.elf"}
        ]))?;
        project.configurations[0].images = serde_json::from_value(
            json!([{"image":project.images[0].key,"unit":"main","artifact":"app"}]),
        )?;
        let local = serde_json::from_value(
            json!({"schemaVersion":1,"projectId":project.id,"tools":{"hook/cmake":std::env::var("BKPT_TEST_CMAKE")?,"cmake":std::env::var("BKPT_TEST_CMAKE")?,"ninja":std::env::var("BKPT_TEST_NINJA")?,"default/main/compiler_c":std::env::var("BKPT_TEST_ARM_GCC")?},"buildDirectories":{"default":{"main":build}}}),
        )?;
        Ok(Self {
            _temporary: temporary,
            source,
            build,
            project,
            local,
        })
    }
    fn save(&self) -> Result<()> {
        let loaded = WorkspaceSettings::load(&self.source)?;
        let saved = service::save_settings(
            loaded,
            &self.project,
            &self.local,
            None,
        );
        ensure!(saved.error.is_none(), "{:?}", saved.error);
        Ok(())
    }
    async fn run(&self, operation: &Operation) -> Result<service::ProjectOutcome> {
        self.save()?;
        service::run_project(
            &self.source,
            "default",
            &[self.project.images[0].key.clone()],
            true,
            operation,
        )
        .await
    }
}

fn dirty(build: &Path) -> Result<bool> {
    Ok(
        serde_json::from_slice::<serde_json::Value>(&fs::read(build.join(".bkpt-build.json"))?)?["requiresConfigure"]
            == true,
    )
}

#[tokio::test]
#[ignore = "Requires explicit CMake, Ninja and ARM GCC; no hardware"]
async fn generation_precedes_native_discovery_and_signing_uses_fresh_separate_output() -> Result<()>
{
    let mut fixture = Fixture::new()?;
    fs::write(fixture.source.join("empty-input.txt"), "")?;
    fixture.project.configurations[0].units[0].hooks[0]
        .inputs
        .push("empty-input.txt".into());
    fixture.project.configurations[0].units[0].hooks[0]
        .outputs
        .push("empty.h".into());
    let generator = fs::read_to_string(fixture.source.join("generate.cmake"))?;
    fs::write(
        fixture.source.join("generate.cmake"),
        format!("{generator}\nfile(WRITE \"${{ROOT}}/empty.h\" \"\")\n"),
    )?;
    let scripts = fs::read(fixture.source.join("generate.cmake"))?;
    let first = fixture.run(&operation()?).await?;
    ensure!(first.failure.is_none(), "{:?}", first.failure);
    let artifact = &first.units["main"].artifacts["app"];
    artifact.verify()?;
    first.units["main"].hook_outputs["generate/3"].verify()?;
    assert_eq!(
        artifact.path,
        fixture.build.join("signed.elf").canonicalize()?
    );
    let (_, linked) = first.units["main"]
        .cmake()
        .unwrap()
        .executable_artifact("app")?;
    let raw = fs::read(fixture.build.join(&linked.path))?;
    assert_eq!(
        artifact.verified_bytes()?,
        [raw.as_slice(), b"signed"].concat()
    );
    assert!(!fixture.source.join("CMakeLists.txt").exists());
    let second = fixture.run(&operation()?).await?;
    ensure!(second.failure.is_none(), "{:?}", second.failure);
    assert!(artifact.verify().is_err());
    assert_eq!(
        second.units["main"].artifacts["app"].verified_bytes()?,
        [raw.as_slice(), b"signed"].concat()
    );
    assert_eq!(fs::read(fixture.source.join("generate.cmake"))?, scripts);
    fs::write(
        fixture.source.join("generated.h"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#define GENERATED 9\n",
    )?;
    assert!(second.units["main"].artifacts["app"].verify().is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "Requires explicit CMake, Ninja and ARM GCC; no hardware"]
async fn failures_in_every_phase_and_optional_failures_never_authorize_an_image() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let success = fixture.run(&operation()?).await?;
    ensure!(success.failure.is_none(), "{:?}", success.failure);
    let original = fixture.project.clone();
    for phase in [
        Phase::BeforeConfigure,
        Phase::BeforeBuild,
        Phase::AfterBuild,
    ] {
        fixture.project = original.clone();
        let mut failing = hook(phase)?;
        failing.arguments = vec!["-E".into(), "false".into()];
        fixture.project.configurations[0].units[0]
            .hooks
            .push(failing);
        let outcome = fixture.run(&operation()?).await?;
        assert!(
            outcome
                .failure
                .as_ref()
                .is_some_and(|error| error.contains("Hook Script failed")),
            "{:?}",
            outcome.failure
        );
        assert!(dirty(&fixture.build)?);
        assert!(success.units["main"].artifacts["app"].verify().is_err());
    }
    fixture.project.configurations[0].units[0]
        .hooks
        .last_mut()
        .context("hook")?
        .required = false;
    let optional = fixture.run(&operation()?).await?;
    assert!(optional.units["main"].artifacts.is_empty());
    assert!(!optional.units["main"].warnings.is_empty());
    assert!(dirty(&fixture.build)?);
    fixture.project = original;
    let hook = &mut fixture.project.configurations[0].units[0].hooks[1];
    hook.arguments = vec![
        "-E".into(),
        "echo_append".into(),
        "unproduced output".into(),
    ];
    let missing = fixture.run(&operation()?).await?;
    assert!(
        missing
            .failure
            .as_ref()
            .is_some_and(|error| error.contains("did not produce")),
        "{:?}",
        missing.failure
    );
    assert!(dirty(&fixture.build)?);
    Ok(())
}

#[tokio::test]
#[ignore = "Requires explicit CMake, Ninja and ARM GCC; no hardware"]
async fn cancellation_timeout_project_exclusion_and_in_place_signing_fail_closed() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let success = fixture.run(&operation()?).await?;
    ensure!(success.failure.is_none(), "{:?}", success.failure);
    let (_, linked) = success.units["main"]
        .cmake()
        .unwrap()
        .executable_artifact("app")?;
    let linked_path = fixture.build.join(&linked.path);
    let original_image = fs::read(&linked_path)?;
    fs::write(
        fixture.source.join("sleep.cmake"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\nfile(WRITE \"${MARKER}\" ready)\nexecute_process(COMMAND \"${CMAKE_COMMAND}\" -E sleep 10)\n",
    )?;
    let mut sleeping = hook(Phase::BeforeBuild)?;
    sleeping.arguments = vec![
        "-DMARKER=${buildDir}/hook.marker".into(),
        "-P".into(),
        "${sourceDir}/sleep.cmake".into(),
    ];
    sleeping.inputs = vec!["sleep.cmake".into()];
    fixture.project.configurations[0].units[0]
        .hooks
        .push(sleeping);
    fixture.save()?;
    let op = operation()?;
    let cancelled = op.cancelled.clone();
    let source = fixture.source.clone();
    let key = fixture.project.images[0].key.clone();
    let task = tokio::spawn(async move {
        service::run_project(&source, "default", &[key], true, &op).await
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !fixture.build.join("hook.marker").exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(fixture.build.join("hook.marker").exists());
    let competing = fixture.run(&operation()?).await.expect_err("project lease");
    assert!(competing.to_string().contains("Another BKPT build"));
    cancelled.store(true, Ordering::Release);
    let outcome = task.await??;
    assert!(
        outcome
            .failure
            .as_ref()
            .is_some_and(|error| error.contains("cancelled=true"))
    );
    assert!(dirty(&fixture.build)?);
    fixture.project.configurations[0].units[0]
        .hooks
        .last_mut()
        .context("sleep")?
        .timeout_seconds = Some(1);
    let timed = fixture.run(&operation()?).await?;
    assert!(
        timed
            .failure
            .as_ref()
            .is_some_and(|error| error.contains("timed out=true")),
        "{:?}",
        timed.failure
    );
    fixture.project.configurations[0].units[0].hooks.pop();
    fixture.project.configurations[0].units[0].hooks.remove(0);
    let original_signer = fs::read(fixture.source.join("sign.cmake"))?;
    fs::write(
        fixture.source.join("sign.cmake"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\nfile(APPEND \"${INPUT}\" BAD)\nfile(COPY_FILE \"${INPUT}\" \"${OUTPUT}\")\n",
    )?;
    let mutated = fixture.run(&operation()?).await?;
    assert!(
        mutated
            .failure
            .as_ref()
            .is_some_and(|error| error.contains("changed a linked image")),
        "{:?}",
        mutated.failure
    );
    assert!(dirty(&fixture.build)?);
    assert!(fs::read(&linked_path)?.ends_with(b"BAD"));
    fs::write(fixture.source.join("sign.cmake"), original_signer)?;
    fixture.save()?;
    let configured = service::run_project(
        &fixture.source,
        "default",
        &[],
        false,
        &operation()?,
    )
    .await?;
    ensure!(configured.failure.is_none(), "{:?}", configured.failure);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(
            fixture.build.join(".bkpt-build.json")
        )?)?["requiresRebuild"],
        true
    );
    let repaired = fixture.run(&operation()?).await?;
    ensure!(repaired.failure.is_none(), "{:?}", repaired.failure);
    assert_eq!(fs::read(&linked_path)?, original_image);
    repaired.units["main"].artifacts["app"].verify()?;
    Ok(())
}

#[tokio::test]
#[ignore = "Requires explicit CMake, Ninja and ARM GCC; no hardware"]
async fn dependency_image_hooks_run_and_warning_prevents_dependent_receipts() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let mut dependent = fixture.project.configurations[0].units[0].clone();
    dependent.id = "dependent".into();
    dependent.label = "Dependent image".into();
    dependent.depends_on = vec!["main".into()];
    dependent.hooks.clear();
    fixture.project.configurations[0].units.push(dependent);
    let mut image = fixture.project.images[0].clone();
    image.key.image_id = "dependent".into();
    fixture.project.images.push(image.clone());
    let mut binding = fixture.project.configurations[0].images[0].clone();
    binding.image = image.key.clone();
    binding.unit = "dependent".into();
    fixture.project.configurations[0].images.push(binding);
    fixture
        .local
        .build_directories
        .get_mut("default")
        .context("default")?
        .insert(
            "dependent".into(),
            fixture
                ._temporary
                .path()
                .join("dependent-build")
                .to_string_lossy()
                .into_owned(),
        );
    fixture.local.tools.insert(
        "default/dependent/compiler_c".into(),
        std::env::var("BKPT_TEST_ARM_GCC")?,
    );
    fixture.save()?;
    let built = service::run_project(
        &fixture.source,
        "default",
        &[image.key.clone()],
        true,
        &operation()?,
    )
    .await?;
    ensure!(built.failure.is_none(), "{:?}", built.failure);
    built.units["main"].artifacts["app"].verify()?;
    built.units["dependent"].artifacts["app"].verify()?;
    let mut warning = hook(Phase::AfterBuild)?;
    warning.required = false;
    warning.arguments = vec!["-E".into(), "false".into()];
    fixture.project.configurations[0].units[0]
        .hooks
        .push(warning);
    fixture.save()?;
    let failed = service::run_project(
        &fixture.source,
        "default",
        &[image.key],
        true,
        &operation()?,
    )
    .await?;
    assert!(
        failed
            .failure
            .as_ref()
            .is_some_and(|failure| failure.contains("Skipped Dependent image")),
        "{:?}",
        failed.failure
    );
    assert!(!failed.units.contains_key("dependent"));
    assert!(failed.units["main"].artifacts.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "Requires explicit CMake, Ninja and ARM GCC; no hardware"]
async fn pre_hooks_and_external_artifact_edits_cannot_be_adopted_by_an_incremental_build()
-> Result<()> {
    let mut fixture = Fixture::new()?;
    let first = fixture.run(&operation()?).await?;
    ensure!(first.failure.is_none(), "{:?}", first.failure);
    let (_, artifact) = first.units["main"]
        .cmake()
        .unwrap()
        .executable_artifact("app")?;
    let path = fixture.build.join(&artifact.path);
    let original = fs::read(&path)?;
    fixture.project.configurations[0].units[0].hooks.remove(0);
    fs::write(
        fixture.source.join("modify.cmake"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\nfile(APPEND \"${IMAGE}\" BAD)\n",
    )?;
    let mut modifier = hook(Phase::BeforeBuild)?;
    modifier.arguments = vec![
        format!("-DIMAGE=${{buildDir}}/{}", artifact.path.replace('\\', "/")),
        "-P".into(),
        "${sourceDir}/modify.cmake".into(),
    ];
    modifier.inputs = vec!["modify.cmake".into()];
    fixture.project.configurations[0].units[0]
        .hooks
        .push(modifier);
    let changed = fixture.run(&operation()?).await?;
    assert!(
        changed
            .failure
            .as_ref()
            .is_some_and(|error| error.contains("Before-build hook changed")),
        "{:?}",
        changed.failure
    );
    fixture.project.configurations[0].units[0]
        .hooks
        .last_mut()
        .context("modifier")?
        .phase = Phase::BeforeConfigure;
    let repaired = fixture.run(&operation()?).await?;
    ensure!(repaired.failure.is_none(), "{:?}", repaired.failure);
    assert_eq!(fs::read(&path)?, original);
    fixture.project.configurations[0].units[0].hooks.pop();
    fs::write(&path, [original.as_slice(), b"EXTERNAL"].concat())?;
    let repaired = fixture.run(&operation()?).await?;
    ensure!(repaired.failure.is_none(), "{:?}", repaired.failure);
    assert_eq!(fs::read(&path)?, original);
    fixture.project.configurations[0].units[0].hooks[0]
        .inputs
        .push(format!(
            "${{buildDir}}/{}",
            artifact.path.replace('\\', "/")
        ));
    let rejected = fixture
        .run(&operation()?)
        .await
        .expect_err("build input cannot be prequalified");
    assert!(
        rejected.to_string().contains("produced by a build"),
        "{rejected:#}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "Requires explicit CMake, Ninja and ARM GCC; no hardware"]
async fn partial_image_build_cannot_consume_a_skipped_hooks_old_output() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let mut target =
        fixture.project.configurations[0].units[0].provider.settings["targets"][0].clone();
    target["name"] = json!("second");
    fixture.project.configurations[0].units[0].provider.settings["targets"]
        .as_array_mut()
        .context("targets")?
        .push(target);
    let mut image = fixture.project.images[0].clone();
    image.key.image_id = "second".into();
    fixture.project.images.push(image.clone());
    let mut binding = fixture.project.configurations[0].images[0].clone();
    binding.image = image.key.clone();
    binding.artifact = "second".into();
    fixture.project.configurations[0].images.push(binding);
    let mut consumer = hook(Phase::AfterBuild)?;
    consumer.arguments = vec![
        "-E".into(),
        "copy".into(),
        "${buildDir}/signed.elf".into(),
        "${buildDir}/package.bin".into(),
    ];
    consumer.inputs = vec!["${buildDir}/signed.elf".into()];
    consumer.outputs = vec!["${buildDir}/package.bin".into()];
    fixture.project.configurations[0].units[0]
        .hooks
        .push(consumer);
    fixture.save()?;
    let both = fixture
        .project
        .images
        .iter()
        .map(|image| image.key.clone())
        .collect::<Vec<_>>();
    let built = service::run_project(
        &fixture.source,
        "default",
        &both,
        true,
        &operation()?,
    )
    .await?;
    ensure!(built.failure.is_none(), "{:?}", built.failure);
    let partial = service::run_project(
        &fixture.source,
        "default",
        &[image.key],
        true,
        &operation()?,
    )
    .await?;
    assert!(
        partial
            .failure
            .as_ref()
            .is_some_and(|error| error.contains("producer did not run in this operation")),
        "{:?}",
        partial.failure
    );
    // Configure metadata may survive a failed build for editor indexing, but
    // stale hook products must never gain an artifact receipt.
    assert!(!partial.units.is_empty());
    assert!(
        partial
            .units
            .values()
            .all(|unit| unit.artifacts.is_empty() && unit.hook_outputs.is_empty())
    );
    assert!(dirty(&fixture.build)?);
    Ok(())
}

#[tokio::test]
#[ignore = "Requires explicit CMake, Ninja and ARM GCC; no hardware"]
async fn configure_only_cannot_consume_a_dependency_post_build_output_from_an_old_run() -> Result<()>
{
    let mut fixture = Fixture::new()?;
    fixture.build = fixture.source.join("build-main");
    fixture
        .local
        .build_directories
        .get_mut("default")
        .context("default")?
        .insert("main".into(), fixture.build.to_string_lossy().into_owned());
    let mut dependent = fixture.project.configurations[0].units[0].clone();
    dependent.id = "dependent".into();
    dependent.label = "Dependent".into();
    dependent.depends_on = vec!["main".into()];
    let mut consumer = hook(Phase::BeforeConfigure)?;
    consumer.arguments = vec![
        "-E".into(),
        "copy".into(),
        "${projectDir}/build-main/signed.elf".into(),
        "${buildDir}/consumed.bin".into(),
    ];
    consumer.inputs = vec!["build-main/signed.elf".into()];
    consumer.outputs = vec!["${buildDir}/consumed.bin".into()];
    dependent.hooks = vec![consumer];
    fixture.project.configurations[0].units.push(dependent);
    let mut image = fixture.project.images[0].clone();
    image.key.image_id = "dependent".into();
    fixture.project.images.push(image.clone());
    let mut binding = fixture.project.configurations[0].images[0].clone();
    binding.image = image.key.clone();
    binding.unit = "dependent".into();
    fixture.project.configurations[0].images.push(binding);
    fixture
        .local
        .build_directories
        .get_mut("default")
        .context("default")?
        .insert(
            "dependent".into(),
            fixture
                .source
                .join("build-dependent")
                .to_string_lossy()
                .into_owned(),
        );
    fixture.local.tools.insert(
        "default/dependent/compiler_c".into(),
        std::env::var("BKPT_TEST_ARM_GCC")?,
    );
    fixture.save()?;
    let built = service::run_project(
        &fixture.source,
        "default",
        &[image.key],
        true,
        &operation()?,
    )
    .await?;
    ensure!(built.failure.is_none(), "{:?}", built.failure);
    let configured = service::run_project(
        &fixture.source,
        "default",
        &[],
        false,
        &operation()?,
    )
    .await?;
    assert!(
        configured
            .failure
            .as_ref()
            .is_some_and(|error| error.contains("producer did not run in this operation")),
        "{:?}",
        configured.failure
    );
    assert!(!configured.units.contains_key("dependent"));
    Ok(())
}
