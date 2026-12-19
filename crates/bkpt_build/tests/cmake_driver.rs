// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result};
use bkpt_build::{
    cmake::Membership,
    cmake_driver::{CmakeSettings, CmakeUnit, Operation},
    execution::{self, OutputBuffer},
};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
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

#[tokio::test]
#[ignore = "Requires explicit CMake 4.3+, Ninja and ARM GCC paths; no hardware"]
async fn build_presets_preserve_targets_environment_and_local_output_override() -> Result<()> {
    let root = tempfile::tempdir()?;
    let source = root.path().join("source");
    fs::create_dir(&source)?;
    fs::write(
        source.join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\nint main(void) { return 0; }\n",
    )?;
    fs::write(
        source.join("CMakeLists.txt"),
        r#"# SPDX-License-Identifier: GPL-3.0-or-later
cmake_minimum_required(VERSION 3.31)
project(Presets C)
add_executable(firmware EXCLUDE_FROM_ALL main.c)
target_link_options(firmware PRIVATE -nostdlib -Wl,-e,main)
add_custom_command(TARGET firmware PRE_LINK COMMAND "${CMAKE_COMMAND}" "-DCONFIG=$<CONFIG>" -P "${CMAKE_SOURCE_DIR}/marker.cmake")
add_custom_target(preset_only COMMAND "${CMAKE_COMMAND}" -P "${CMAKE_SOURCE_DIR}/check.cmake")
"#,
    )?;
    fs::write(
        source.join("check.cmake"),
        r#"# SPDX-License-Identifier: GPL-3.0-or-later
if(DEFINED ENV{CONFIGURE_ONLY} OR NOT "$ENV{BUILD_ONLY}" STREQUAL "from build preset")
 message(FATAL_ERROR "Build preset environment was changed")
endif()
file(WRITE preset.marker "$ENV{BUILD_ONLY}")
"#,
    )?;
    fs::write(
        source.join("marker.cmake"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\nfile(WRITE actual-config.marker \"${CONFIG}\")\n",
    )?;
    let presets = serde_json::to_vec(&serde_json::json!({
        "version":6,
        "configurePresets":[{"name":"configure", "generator":"Ninja Multi-Config", "binaryDir":"${sourceDir}/must-not-be-created", "environment":{"CONFIGURE_ONLY":"yes"}, "cacheVariables":{
            "CMAKE_MAKE_PROGRAM":std::env::var("BKPT_TEST_NINJA")?,
            "CMAKE_C_COMPILER":std::env::var("BKPT_TEST_ARM_GCC")?,
            "CMAKE_SYSTEM_NAME":"Generic", "CMAKE_TRY_COMPILE_TARGET_TYPE":"STATIC_LIBRARY"
        }}],
        "buildPresets":[{"name":"build-base","hidden":true,"configurePreset":"configure","configuration":"Debug","inheritConfigureEnvironment":false,"environment":{"BUILD_ONLY":"from build preset"},"jobs":1,"verbose":true,"targets":["preset_only"]}, {"name":"build","inherits":"build-base"}]
    }))?;
    fs::write(source.join("CMakePresets.json"), &presets)?;
    let mut environment = execution::base_environment();
    #[cfg(windows)]
    environment.insert(
        "PATH".into(),
        PathBuf::from(std::env::var_os("SystemRoot").context("SystemRoot")?)
            .join("System32")
            .to_string_lossy()
            .into_owned(),
    );
    #[cfg(unix)]
    environment.insert("PATH".into(), "/usr/bin:/bin".into());
    let unit = CmakeUnit {
        source: source.clone(),
        build: root.path().join("local-build"),
        cmake: PathBuf::from(
            std::env::var_os("BKPT_TEST_CMAKE_PRESETS").context("CMake 4.3+ fixture")?,
        ),
        environment,
        identity: "preset-test".into(),
        tool_source: None,
        settings: CmakeSettings {
            configure_preset: Some("configure".into()),
            build_preset: Some("build".into()),
            ..Default::default()
        },
    };
    let run = operation()?;
    let configured = run.execute(&unit, Some(&[])).await.with_context(|| {
        run.output
            .lock()
            .expect("test output")
            .chunks()
            .iter()
            .map(|chunk| String::from_utf8_lossy(&chunk.bytes))
            .collect::<String>()
    })?;
    assert!(configured.artifacts.is_empty());
    assert_eq!(configured.snapshot.configuration, "Debug");
    assert_eq!(
        fs::read_to_string(unit.build.join("preset.marker"))?,
        "from build preset"
    );
    let built = operation()?
        .execute(&unit, Some(&["firmware".into()]))
        .await?;
    assert_eq!(built.artifacts.len(), 1);
    built.artifacts["firmware"].verify()?;
    assert!(!source.join("must-not-be-created").exists());
    assert_eq!(fs::read(source.join("CMakePresets.json"))?, presets);
    let mut default_preset: serde_json::Value = serde_json::from_slice(&presets)?;
    default_preset["buildPresets"][0]
        .as_object_mut()
        .context("build preset")?
        .remove("configuration");
    default_preset["configurePresets"][0]["cacheVariables"]["CMAKE_DEFAULT_BUILD_TYPE"] =
        "Release".into();
    default_preset["buildPresets"][0]["environment"]["CMAKE_CONFIG_TYPE"] = "Debug".into();
    fs::write(
        source.join("CMakePresets.json"),
        serde_json::to_vec(&default_preset)?,
    )?;
    let default_built = operation()?
        .execute(&unit, Some(&["firmware".into()]))
        .await?;
    assert_eq!(default_built.snapshot.configuration, "Release");
    assert_eq!(
        fs::read_to_string(unit.build.join("actual-config.marker"))?,
        "Release"
    );
    default_built.artifacts["firmware"].verify()?;
    let mut mismatched = unit.clone();
    mismatched.settings.configure_preset = Some("wrong-configure-preset".into());
    mismatched.build = root.path().join("mismatched-build");
    let rejected = operation()?
        .execute(&mismatched, None)
        .await
        .expect_err("pairing gate");
    assert!(format!("{rejected:#}").contains("uses configure preset configure"));
    assert!(!mismatched.build.exists());
    let mut old = unit.clone();
    old.cmake = PathBuf::from(std::env::var_os("BKPT_TEST_CMAKE").context("Old CMake")?);
    old.build = root.path().join("old-build");
    let rejected = operation()?
        .execute(&old, None)
        .await
        .expect_err("version gate");
    assert!(format!("{rejected:#}").contains("4.3"));
    assert!(!old.build.exists());
    Ok(())
}

#[tokio::test]
#[ignore = "Requires explicit installed CMake/Ninja/ARM GCC paths; creates disposable images without hardware"]
async fn configure_and_build_two_images_preserves_source_and_never_accepts_stale_outputs()
-> Result<()> {
    let root = tempfile::Builder::new()
        .prefix("BKPT native Ω ")
        .tempdir()?;
    let source = root.path().join("source");
    fs::create_dir(&source)?;
    let cmake = PathBuf::from(std::env::var_os("BKPT_TEST_CMAKE").context("CMake")?);
    let ninja = std::env::var("BKPT_TEST_NINJA")?;
    let compiler = std::env::var("BKPT_TEST_ARM_GCC")?;
    let recipe = "# SPDX-License-Identifier: GPL-3.0-or-later\ncmake_minimum_required(VERSION 3.31)\nproject(Pair C)\nforeach(core cm4 cm7)\nadd_executable(${core} ${core}.c)\nset_target_properties(${core} PROPERTIES SUFFIX .elf)\ntarget_link_options(${core} PRIVATE -nostdlib -Wl,-e,main)\nendforeach()\ntarget_compile_options(cm4 PRIVATE -mcpu=cortex-m4 -mthumb)\ntarget_compile_options(cm7 PRIVATE -mcpu=cortex-m7 -mthumb)\n";
    fs::write(source.join("CMakeLists.txt"), recipe)?;
    let code = "// SPDX-License-Identifier: GPL-3.0-or-later\nint main(void) { return 0; }\n";
    for name in ["cm4.c", "cm7.c"] {
        fs::write(source.join(name), code)?;
    }
    fs::write(
        source.join("excluded.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#error must not compile\n",
    )?;
    let mut environment = execution::base_environment();
    #[cfg(windows)]
    environment.insert(
        "PATH".into(),
        PathBuf::from(std::env::var_os("SystemRoot").context("SystemRoot")?)
            .join("System32")
            .to_string_lossy()
            .into_owned(),
    );
    #[cfg(unix)]
    environment.insert("PATH".into(), "/usr/bin:/bin".into());
    let unit = CmakeUnit {
        source: source.clone(),
        build: root.path().join("build"),
        cmake,
        environment,
        identity: "fixture/host/Factory/pair".into(),
        tool_source: None,
        settings: CmakeSettings {
            generator: Some("Ninja".into()),
            configuration: "Factory".into(),
            cache_variables: BTreeMap::from([
                ("CMAKE_C_COMPILER".into(), compiler.replace('\\', "/")),
                ("CMAKE_MAKE_PROGRAM".into(), ninja.replace('\\', "/")),
                ("CMAKE_SYSTEM_NAME".into(), "Generic".into()),
                (
                    "CMAKE_TRY_COMPILE_TARGET_TYPE".into(),
                    "STATIC_LIBRARY".into(),
                ),
                ("CMAKE_BUILD_TYPE".into(), "Factory".into()),
            ]),
            ..Default::default()
        },
    };
    let configured = operation()?.execute(&unit, None).await?;
    assert!(configured.artifacts.is_empty());
    assert_eq!(configured.snapshot.configuration, "Factory");
    let mut canonical = unit.clone();
    canonical.source = canonical.source.canonicalize()?;
    canonical.build = canonical.build.canonicalize()?;
    operation()?.execute(&canonical, None).await?;
    let targets = vec!["cm4".into(), "cm7".into()];
    let built = operation()?.execute(&unit, Some(&targets)).await?;
    assert_eq!(built.artifacts.len(), 2);
    for artifact in built.artifacts.values() {
        artifact.verify()?;
        assert!(!artifact.verified_bytes()?.is_empty());
    }
    assert_ne!(built.artifacts["cm4"].path, built.artifacts["cm7"].path);
    let (target, _) = built.snapshot.executable_artifact("cm7")?;
    assert_eq!(
        built.snapshot.membership(&target.id, "cm4.c")?,
        Membership::NotListed
    );
    assert_eq!(fs::read_to_string(source.join("CMakeLists.txt"))?, recipe);
    assert_eq!(fs::read_dir(&source)?.count(), 4);
    fs::write(
        source.join("cm7.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#error deliberately broken\n",
    )?;
    assert!(operation()?.execute(&unit, Some(&targets)).await.is_err());
    assert!(built.artifacts["cm7"].path.exists()); // Presence cannot satisfy a failed build.
    assert!(built.artifacts["cm7"].verify().is_err());
    fs::write(source.join("cm7.c"), code)?;
    let cancelled = operation()?;
    cancelled.cancelled.store(true, Ordering::Release);
    assert!(cancelled.execute(&unit, Some(&targets)).await.is_err());
    // A setup recreated over the same source, folder and tools keeps the
    // folder, and has to build its images itself.
    let stamp = || -> Result<serde_json::Value> {
        Ok(serde_json::from_slice(&fs::read(unit.build.join(".bkpt-build.json"))?)?)
    };
    let cached = |name: &str| -> Result<bool> {
        Ok(fs::read_to_string(unit.build.join("CMakeCache.txt"))?.lines().any(|line| line.starts_with(name)))
    };
    let mut variant = unit.clone();
    variant.settings.cache_variables.insert("FW_VARIANT".into(), "factory".into());
    operation()?.execute(&variant, None).await?;
    assert!(cached("FW_VARIANT")?);
    let mut recreated = unit.clone();
    recreated.identity = "fixture/host/Recreated/pair".into();
    let taking = operation()?;
    taking.execute(&recreated, None).await?;
    let said: String = taking
        .output
        .lock()
        .expect("test output")
        .chunks()
        .iter()
        .map(|chunk| String::from_utf8_lossy(&chunk.bytes).into_owned())
        .collect();
    assert!(said.contains("An earlier project setup configured this build folder"), "{said}");
    assert!(!cached("FW_VARIANT")?, "a setting only the earlier setup gave does not survive in the cache");
    let taken = stamp()?;
    assert_eq!(taken["freshConfigure"], false);
    assert_eq!(taken["identity"]["binding"], "fixture/host/Recreated/pair");
    assert_eq!(taken["requiresRebuild"], true);
    assert_eq!(taken["linkedArtifacts"], serde_json::json!({}), "images the earlier setup linked are not this one's");
    let rebuilt = operation()?.execute(&recreated, Some(&targets)).await?;
    assert_eq!(rebuilt.artifacts.len(), 2);
    for artifact in rebuilt.artifacts.values() {
        artifact.verify()?;
    }
    assert_eq!(stamp()?["requiresRebuild"], false);
    let mut foreign = recreated.clone();
    foreign.identity = "another-host".into();
    foreign.settings.cache_variables.insert("CMAKE_SYSTEM_PROCESSOR".into(), "arm".into());
    let refused = operation()?.execute(&foreign, None).await.err().context("another toolchain reused the folder")?;
    assert!(format!("{refused:#}").contains("compiler or toolchain file"), "{refused:#}");
    assert_eq!(stamp()?["identity"]["binding"], "fixture/host/Recreated/pair", "a refused setup leaves the folder as it is");
    operation()?.execute(&unit, Some(&targets)).await?;
    assert_eq!(stamp()?["identity"]["binding"], "fixture/host/Factory/pair");
    let mut wrong_configuration = unit.clone();
    wrong_configuration.settings.configuration = "Missing".into();
    wrong_configuration.build = root.path().join("wrong-config");
    assert!(
        operation()?
            .execute(&wrong_configuration, None)
            .await
            .is_err()
    );
    let mut in_source = unit.clone();
    in_source.build = source.clone();
    assert!(operation()?.execute(&in_source, None).await.is_err());
    fs::write(&built.artifacts["cm4"].path, b"changed image")?;
    assert!(built.artifacts["cm4"].verify().is_err());

    let mut preset_unit = unit.clone();
    preset_unit.build = root.path().join("preset-build");
    preset_unit.settings.configuration.clear();
    preset_unit.settings.configure_preset = Some("FactoryPreset".into());
    fs::write(
        source.join("CMakePresets.json"),
        serde_json::to_vec_pretty(&serde_json::json!({"version":6,"configurePresets":[
            {"name":"base","hidden":true,"generator":"Ninja","cacheVariables":unit.settings.cache_variables,"environment":{"BKPT_PRESET_VALUE":"inherited Ω value"}},
            {"name":"FactoryPreset","inherits":"base","binaryDir":"${sourceDir}/unused-preset-directory"}
        ]}))?,
    )?;
    fs::write(
        source.join("check-env.cmake"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\nif(NOT \"$ENV{BKPT_PRESET_VALUE}\" STREQUAL \"inherited Ω value\")\nmessage(FATAL_ERROR \"Preset environment did not reach build\")\nendif()\n",
    )?;
    fs::write(
        source.join("CMakeLists.txt"),
        format!(
            "{recipe}\nadd_custom_command(TARGET cm7 PRE_BUILD COMMAND ${{CMAKE_COMMAND}} -P ${{CMAKE_SOURCE_DIR}}/check-env.cmake)\n"
        ),
    )?;
    let preset_contents = fs::read(source.join("CMakePresets.json"))?;
    let preset_operation = operation()?;
    let preset_built = preset_operation
        .execute(&preset_unit, Some(&targets))
        .await
        .with_context(|| {
            let buffer = preset_operation.output.lock().expect("test output");
            buffer
                .chunks()
                .iter()
                .map(|chunk| String::from_utf8_lossy(&chunk.bytes))
                .collect::<String>()
        })?;
    assert_eq!(preset_built.artifacts.len(), 2);
    assert!(!source.join("unused-preset-directory").exists());
    assert!(
        !preset_unit
            .build
            .join(".bkpt-cmake/environment.json")
            .exists()
    );
    assert_eq!(fs::read(source.join("CMakePresets.json"))?, preset_contents);

    fs::write(
        source.join("CMakeLists.txt"),
        format!(
            "{recipe}\nfile(WRITE \"${{CMAKE_BINARY_DIR}}/started.marker\" \"started\")\nexecute_process(COMMAND ${{CMAKE_COMMAND}} -E sleep 30)\n"
        ),
    )?;
    let mid_cancel = operation()?;
    let flag = mid_cancel.cancelled.clone();
    let cancelling_unit = preset_unit.clone();
    let task = tokio::spawn(async move { mid_cancel.execute(&cancelling_unit, None).await });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !preset_unit.build.join("started.marker").exists() && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    flag.store(true, Ordering::Release);
    let cancelling_at = std::time::Instant::now();
    let cancelled = task.await?.expect_err("configure should be cancelled");
    assert!(format!("{cancelled:#}").contains("cancelled=true"));
    assert!(cancelling_at.elapsed() < Duration::from_secs(5));
    assert!(
        !preset_unit
            .build
            .join(".bkpt-cmake/environment.json")
            .exists()
    );
    assert!(preset_unit.build.join("started.marker").exists());
    assert!(preset_built.artifacts["cm7"].verify().is_err());
    let mut nonempty = unit.clone();
    nonempty.build = root.path().join("user-folder");
    fs::create_dir(&nonempty.build)?;
    fs::write(nonempty.build.join("keep.txt"), "keep")?;
    assert!(operation()?.execute(&nonempty, None).await.is_err());
    assert_eq!(fs::read_dir(&nonempty.build)?.count(), 1);
    fs::write(source.join("CMakeLists.txt"), recipe)?;
    let mut project = bkpt_build::service::new_cmake_project("Service fixture", "arm")?;
    let mut settings = unit.settings.clone();
    settings.cache_variables.remove("CMAKE_C_COMPILER");
    settings.cache_variables.remove("CMAKE_MAKE_PROGRAM");
    project.configurations[0].units[0].provider.settings = serde_json::to_value(settings)?
        .as_object()
        .context("settings")?
        .clone();
    project.configurations[0]
        .images
        .push(bkpt_build::ImageBinding {
            image: project.images[0].key.clone(),
            unit: "main".into(),
            artifact: "cm7".into(),
            extra: Default::default(),
        });
    let local: bkpt_build::LocalBindings = serde_json::from_value(serde_json::json!({
        "schemaVersion":1,"projectId":project.id,
        "tools":{"cmake":unit.cmake,"ninja":unit.settings.cache_variables["CMAKE_MAKE_PROGRAM"],"default/main/compiler_c":unit.settings.cache_variables["CMAKE_C_COMPILER"]},
        "buildDirectories":{"default":{"main":root.path().join("service-build")}}
    }))?;
    let loaded = bkpt_build::storage::WorkspaceSettings::load(&source)?;
    loaded.save_build(&project, &local, None)?;
    let outcome = bkpt_build::service::run_project(
        &source,
        "default",
        &[project.images[0].key.clone()],
        true,
        &operation()?,
    )
    .await?;
    assert_eq!(outcome.units["main"].artifacts.len(), 1);
    assert!(outcome.failure.is_none(), "{:?}", outcome.failure);
    outcome.units["main"].artifacts["cm7"].verify()?;
    let reopen = || bkpt_build::service::reopen_saved_project(
        &bkpt_build::storage::WorkspaceSettings::load(&source)?,
        "default",
        Arc::new(AtomicBool::new(false)),
    );
    let restored = reopen()?;
    let image = &restored.units["main"].artifacts["cm7"];
    assert_eq!(image.operation, outcome.units["main"].artifacts["cm7"].operation);
    image.verify()?;
    let original = fs::read(&image.path)?;
    fs::write(&image.path, b"wrong firmware")?;
    assert!(reopen().and_then(|result| result.units["main"].artifacts["cm7"].verify()).is_err());
    fs::write(&image.path, original)?;
    let input = source.join("cm7.c");
    let original = fs::read(&input)?;
    fs::write(&input, "int main(void){return 3;}")?;
    assert!(reopen().is_err());
    fs::write(&input, original)?;
    let shadow = source.join("config.h");
    fs::write(&shadow, "// New candidate earlier in header search order\n")?;
    assert!(reopen().is_err());
    fs::remove_file(shadow)?;
    assert!(reopen().is_ok());
    let settings_path = source.join(".bkpt/bkpt.json");
    let saved_settings = fs::read(&settings_path)?;
    let mut other: serde_json::Value = serde_json::from_slice(&saved_settings)?;
    other["build"]["project"]["configurations"][0]["images"][0]["artifact"] = serde_json::json!("cm4");
    fs::write(&settings_path, serde_json::to_vec(&other)?)?;
    assert!(reopen().is_err());
    fs::write(&settings_path, [saved_settings.as_slice(), b"\n"].concat())?;
    assert!(outcome.units["main"].artifacts["cm7"].verify().is_err());
    fs::write(settings_path, saved_settings)?;

    // A tool check after changing source can leave the old executable on disk.
    // Its mere presence must never turn configure into a completed project build.
    let checked = bkpt_build::service::run_project(
        &source, "default", &[project.images[0].key.clone()], false, &operation()?,
    ).await?;
    assert!(checked.failure.is_none(), "{:?}", checked.failure);
    assert!(image.path.is_file());
    assert!(reopen().is_err());

    let before_environment = bkpt_build::service::environment(&local, "default", "main")?;
    let mut unrelated = local.clone();
    unrelated.tools.insert(
        "gdb".into(),
        root.path()
            .join("debugger/bin/gdb.exe")
            .display()
            .to_string(),
    );
    assert_eq!(
        before_environment,
        bkpt_build::service::environment(&unrelated, "default", "main")?
    );

    // An edit during PRE_BUILD occurs after compilation on Ninja. A receipt must
    // not assert the old binary was compiled from that newly saved source.
    fs::write(
        source.join("mutate.cmake"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\nfile(APPEND \"${INPUT}\" \"\\n// changed during build\\n\")\n",
    )?;
    fs::write(
        source.join("CMakeLists.txt"),
        format!(
            "{recipe}\nadd_custom_command(TARGET cm7 PRE_BUILD COMMAND ${{CMAKE_COMMAND}} -DINPUT=${{CMAKE_SOURCE_DIR}}/cm7.c -P ${{CMAKE_SOURCE_DIR}}/mutate.cmake)\n"
        ),
    )?;
    let mut mutating_unit = unit.clone();
    mutating_unit.build = root.path().join("mutating-build");
    let changed = operation()?
        .execute(&mutating_unit, Some(&targets))
        .await
        .expect_err("source changes during a build invalidate its result");
    assert!(format!("{changed:#}").contains("changed while compiling"));
    fs::write(source.join("CMakeLists.txt"), recipe)?;
    let large_code = format!(
        "/* SPDX-License-Identifier: GPL-3.0-or-later\n{} */\n{code}",
        "asset ".repeat(2 * 1024 * 1024)
    );
    fs::write(source.join("cm7.c"), large_code)?;
    let large = operation()?.execute(&unit, Some(&targets)).await?;
    large.artifacts["cm7"].verify()?;
    let observed = operation()?;
    let observed_output = observed.execute(&unit, Some(&targets)).await?;
    observed.source_changed.store(true, Ordering::Release);
    assert!(observed_output.artifacts["cm7"].verify().is_err());
    fs::write(source.join("CMakePresets.json"), b"{\"unrelated\":true}")?;
    let repeated = operation()?.execute(&unit, Some(&targets)).await?;
    repeated.artifacts["cm7"].verify()?;
    Ok(())
}
