// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result};
use bkpt_build::{
    cmake_driver::{CmakeSettings, CmakeUnit, Operation},
    compile_context::{Database, FileState},
    execution::{self, OutputBuffer},
};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};

const RECIPE: &str = r#"# SPDX-License-Identifier: GPL-3.0-or-later
cmake_minimum_required(VERSION 3.31)
project(Contexts C)
add_library(common STATIC library.c)
target_compile_definitions(common PRIVATE LIBRARY)
foreach(core cm4 cm7)
  add_executable(${core} main.c)
  target_compile_definitions(${core} PRIVATE CORE_${core})
  target_compile_options(${core} PRIVATE -mthumb)
  target_include_directories(${core} PRIVATE "${CMAKE_SOURCE_DIR}/include dir")
  target_link_libraries(${core} PRIVATE common)
  target_link_options(${core} PRIVATE -nostdlib -Wl,-e,main)
endforeach()
target_compile_options(cm4 PRIVATE -mcpu=cortex-m4)
target_compile_options(cm7 PRIVATE -mcpu=cortex-m7)
add_dependencies(cm7 cm4)
"#;

fn operation() -> Result<Operation> {
    Ok(Operation {
        worker: PathBuf::from(env!("CARGO_BIN_EXE_bkpt-build-worker")),
        cancelled: Arc::new(AtomicBool::new(false)),
        source_changed: Arc::new(AtomicBool::new(false)),
        output: Arc::new(Mutex::new(OutputBuffer::new(1024 * 1024)?)),
        timeout: Duration::from_secs(30),
    })
}

fn fixture() -> Result<(tempfile::TempDir, CmakeUnit)> {
    let root = tempfile::Builder::new().prefix("bkpt context ").tempdir()?;
    let source = root.path().join("source");
    fs::create_dir_all(source.join("include dir"))?;
    fs::write(source.join("CMakeLists.txt"), RECIPE)?;
    fs::write(
        source.join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\nint main(void) { return 0; }\n",
    )?;
    fs::write(
        source.join("library.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\nint library(void) { return 1; }\n",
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
        source,
        build: root.path().join("build"),
        cmake: std::env::var_os("BKPT_TEST_CMAKE")
            .context("CMake fixture")?
            .into(),
        environment,
        identity: "context/Factory".into(),
        tool_source: None,
        settings: CmakeSettings {
            generator: Some("Ninja".into()),
            configuration: "Factory".into(),
            cache_variables: BTreeMap::from([
                (
                    "CMAKE_C_COMPILER".into(),
                    std::env::var("BKPT_TEST_ARM_GCC")?.replace('\\', "/"),
                ),
                (
                    "CMAKE_MAKE_PROGRAM".into(),
                    std::env::var("BKPT_TEST_NINJA")?.replace('\\', "/"),
                ),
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
    Ok((root, unit))
}

#[tokio::test]
#[ignore = "Requires CMake, Ninja and ARM GCC fixture paths; no hardware"]
async fn selected_core_uses_exact_commands_and_linked_library_without_order_only_image()
-> Result<()> {
    let (_root, unit) = fixture()?;
    let outcome = operation()?.execute(&unit, Some(&["cm7".into()])).await?;
    let Database::Available(database) = &outcome.compile_database else {
        anyhow::bail!("{:?}", outcome.compile_database)
    };
    for (core, other) in [("cm4", "cm7"), ("cm7", "cm4")] {
        let context = database.for_image(core)?;
        assert!(context.targets.contains(&core.to_owned()));
        assert!(context.targets.contains(&"common".into()));
        assert!(!context.targets.contains(&other.to_owned()));
        assert_eq!(context.commands.len(), 2, "{:?}", context.files);
        assert!(
            context
                .files
                .iter()
                .all(|file| file.state == FileState::Exact)
        );
        let main = context
            .commands
            .iter()
            .find(|row| row.file.ends_with("main.c"))
            .context("main compile row")?;
        let arguments = main.arguments.as_ref().context("arguments")?;
        assert!(arguments.contains(&format!("-DCORE_{core}")));
        assert!(!arguments.contains(&format!("-DCORE_{other}")));
    }
    fs::write(
        unit.source.join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\nint main(void) { return 2; }\n",
    )?;
    database.verify()?;
    fs::write(
        unit.source.join("CMakeLists.txt"),
        format!("{RECIPE}\n# changed recipe\n"),
    )?;
    assert!(database.verify().is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "Requires CMake, Ninja and ARM GCC fixture paths; no hardware"]
async fn explicit_export_off_removes_stale_database_without_failing_build() -> Result<()> {
    let (_root, mut unit) = fixture()?;
    assert!(matches!(
        operation()?.execute(&unit, None).await?.compile_database,
        Database::Available(_)
    ));
    unit.settings
        .cache_variables
        .insert("CMAKE_EXPORT_COMPILE_COMMANDS".into(), "OFF".into());
    let outcome = operation()?.execute(&unit, Some(&["cm4".into()])).await?;
    outcome.artifacts["cm4"].verify()?;
    assert!(matches!(outcome.compile_database, Database::Unavailable(_)));
    assert!(!unit.build.join("compile_commands.json").exists());
    // A preset's explicit choice also wins over the environment default.
    unit.settings
        .cache_variables
        .remove("CMAKE_EXPORT_COMPILE_COMMANDS");
    unit.settings.configure_preset = Some("disabled".into());
    unit.build = unit.build.with_file_name("preset-build");
    fs::write(
        unit.source.join("CMakePresets.json"),
        serde_json::to_vec(
            &serde_json::json!({"version":6,"configurePresets":[{"name":"disabled","cacheVariables":{"CMAKE_EXPORT_COMPILE_COMMANDS":false}}]}),
        )?,
    )?;
    assert!(matches!(
        operation()?.execute(&unit, None).await?.compile_database,
        Database::Unavailable(_)
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "Requires CMake, Ninja and ARM GCC fixture paths; no hardware"]
async fn conflicting_shared_source_is_explicit_and_database_edits_invalidate() -> Result<()> {
    let (_root, unit) = fixture()?;
    fs::write(
        unit.source.join("CMakeLists.txt"),
        format!(
            "{RECIPE}\ntarget_sources(cm7 PRIVATE library.c)\ntarget_compile_definitions(cm7 PRIVATE OTHER_LIBRARY_MODE)\n"
        ),
    )?;
    let outcome = operation()?.execute(&unit, None).await?;
    let Database::Available(database) = &outcome.compile_database else {
        anyhow::bail!("{:?}", outcome.compile_database)
    };
    let context = database.for_image("cm7")?;
    assert_eq!(context.commands.len(), 1, "{:?}", context.files);
    assert_eq!(
        context
            .files
            .iter()
            .find(|file| file.path.ends_with("library.c"))
            .context("library file")?
            .state,
        FileState::Ambiguous
    );
    fs::write(unit.build.join("compile_commands.json"), "[]")?;
    assert!(database.verify().is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "Requires CMake, Ninja and ARM GCC fixture paths; no hardware"]
async fn multi_config_selects_one_configuration_and_unity_is_reported() -> Result<()> {
    let (_root, mut unit) = fixture()?;
    unit.settings.generator = Some("Ninja Multi-Config".into());
    unit.settings.configuration = "Release".into();
    let outcome = operation()?.execute(&unit, None).await?;
    let Database::Available(database) = &outcome.compile_database else {
        anyhow::bail!("{:?}", outcome.compile_database)
    };
    let context = database.for_image("cm7")?;
    assert_eq!(context.commands.len(), 2, "{:?}", context.files);
    assert!(context.commands.iter().all(|row| {
        row.output
            .as_ref()
            .is_some_and(|output| output.replace('\\', "/").contains("Release/"))
    }));
    unit.settings
        .cache_variables
        .insert("CMAKE_UNITY_BUILD".into(), "ON".into());
    let outcome = operation()?.execute(&unit, None).await?;
    let Database::Available(database) = &outcome.compile_database else {
        anyhow::bail!("{:?}", outcome.compile_database)
    };
    let context = database.for_image("cm7")?;
    assert!(
        context
            .files
            .iter()
            .any(|file| matches!(file.state, FileState::Unavailable(_)))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "Requires CMake, Ninja and ARM GCC fixture paths; no hardware"]
async fn compile_failure_keeps_configured_context_but_no_receipts() -> Result<()> {
    use bkpt_build::{LocalBindings, service, storage::WorkspaceSettings};
    let (root, unit) = fixture()?;
    fs::write(
        unit.source.join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#error editing incomplete code\n",
    )?;
    let failure = operation()?
        .execute(&unit, Some(&["cm7".into()]))
        .await
        .expect_err("compile failure");
    let configured = failure
        .downcast_ref::<bkpt_build::cmake_driver::ConfiguredFailure>()
        .context("configure context survives failure")?;
    let Database::Available(database) = &configured.compile_database else {
        anyhow::bail!("{:?}", configured.compile_database)
    };
    assert_eq!(database.for_image("cm7")?.commands.len(), 2);

    let mut project = service::new_cmake_project("Failed compile", "arm")?;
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
    let local: LocalBindings = serde_json::from_value(
        serde_json::json!({"schemaVersion":1,"projectId":project.id,"tools":{"cmake":unit.cmake,"ninja":std::env::var("BKPT_TEST_NINJA")?,"default/main/compiler_c":std::env::var("BKPT_TEST_ARM_GCC")?},"buildDirectories":{"default":{"main":root.path().join("service-build")}}}),
    )?;
    let loaded = WorkspaceSettings::load(&unit.source)?;
    let saved =
        service::save_settings(loaded, &project, &local, None);
    anyhow::ensure!(saved.error.is_none(), "{:?}", saved.error);
    let outcome = service::run_project(
        &unit.source,
        "default",
        &[project.images[0].key.clone()],
        true,
        &operation()?,
    )
    .await?;
    assert!(outcome.failure.is_some());
    assert!(outcome.units["main"].artifacts.is_empty());
    let service::UnitReport::Cmake {
        compile_database: Database::Available(database),
        ..
    } = &outcome.units["main"].report
    else {
        anyhow::bail!("missing failed-build context")
    };
    assert_eq!(database.for_image("cm7")?.commands.len(), 2);
    Ok(())
}

#[tokio::test]
#[ignore = "Requires CMake, Ninja, Make and ARM GCC fixture paths; no hardware"]
async fn subdirectory_link_closure_excludes_order_only_libraries_and_reports_nested_objects()
-> Result<()> {
    for generator in [
        "Ninja",
        if cfg!(windows) {
            "MinGW Makefiles"
        } else {
            "Unix Makefiles"
        },
    ] {
        let (_root, mut unit) = fixture()?;
        for directory in ["app", "lib", "deep"] {
            fs::create_dir(unit.source.join(directory))?;
        }
        fs::write(
            unit.source.join("CMakeLists.txt"),
            "# SPDX-License-Identifier: GPL-3.0-or-later\ncmake_minimum_required(VERSION 3.31)\nproject(Subdirs C)\nadd_subdirectory(deep)\nadd_subdirectory(lib)\nadd_subdirectory(app)\n",
        )?;
        fs::write(
            unit.source.join("deep/CMakeLists.txt"),
            "# SPDX-License-Identifier: GPL-3.0-or-later\nadd_library(base STATIC ../library.c)\nadd_library(objectbits OBJECT ../object.c)\n",
        )?;
        fs::write(
            unit.source.join("object.c"),
            "// SPDX-License-Identifier: GPL-3.0-or-later\nint objectbits(void) { return 4; }\n",
        )?;
        fs::write(
            unit.source.join("lib/CMakeLists.txt"),
            "# SPDX-License-Identifier: GPL-3.0-or-later\nadd_library(common STATIC ../shared.c)\ntarget_link_libraries(common PRIVATE base objectbits)\ntarget_compile_definitions(common PRIVATE \"WORD=\\\"hello world\\\"\")\ntarget_include_directories(common SYSTEM PRIVATE \"${CMAKE_SOURCE_DIR}/include dir\")\n",
        )?;
        fs::write(
            unit.source.join("shared.c"),
            "// SPDX-License-Identifier: GPL-3.0-or-later\nconst char *word(void) { return WORD; }\n",
        )?;
        fs::write(
            unit.source.join("app/CMakeLists.txt"),
            "# SPDX-License-Identifier: GPL-3.0-or-later\nadd_library(unused STATIC ../main.c)\ntarget_compile_definitions(unused PRIVATE WRONG_CORE)\nadd_executable(app ../main.c)\ntarget_link_libraries(app PRIVATE common)\ntarget_link_options(app PRIVATE -nostdlib -Wl,-e,main)\nadd_dependencies(app unused)\n",
        )?;
        unit.settings.generator = Some(generator.into());
        if generator.ends_with("Makefiles") {
            // The qualified ST CMake 4.0.1 MinGW generator does not initialize
            // this cache entry from the environment. An explicit user value works.
            unit.settings
                .cache_variables
                .insert("CMAKE_EXPORT_COMPILE_COMMANDS".into(), "ON".into());
            unit.settings.cache_variables.insert(
                "CMAKE_MAKE_PROGRAM".into(),
                std::env::var("BKPT_TEST_MAKE")
                    .context("Make fixture path")?
                    .replace('\\', "/"),
            );
        }
        let run = operation()?;
        let outcome = run
            .execute(&unit, Some(&["app".into()]))
            .await
            .with_context(|| {
                run.output
                    .lock()
                    .expect("test output")
                    .chunks()
                    .iter()
                    .map(|chunk| String::from_utf8_lossy(&chunk.bytes))
                    .collect::<String>()
            })?;
        let Database::Available(database) = &outcome.compile_database else {
            anyhow::bail!("{generator}: {:?}", outcome.compile_database)
        };
        let context = database.for_image("app")?;
        assert_eq!(context.targets.len(), 3, "{generator}: {context:?}");
        assert!(!context.targets.contains(&"unused".into()));
        assert_eq!(context.commands.len(), 3, "{generator}: {context:?}");
        assert!(
            context
                .issues
                .iter()
                .any(|issue| issue.contains("object-library")),
            "{context:?}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "Requires CMake, Ninja and ARM GCC fixture paths; no hardware"]
async fn identical_shared_commands_are_collapsed_and_missing_target_exports_are_visible()
-> Result<()> {
    let (_root, unit) = fixture()?;
    fs::write(
        unit.source.join("CMakeLists.txt"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\ncmake_minimum_required(VERSION 3.31)\nproject(Shared C)\nadd_library(common STATIC library.c)\nadd_executable(app main.c library.c)\ntarget_link_libraries(app PRIVATE common)\ntarget_link_options(app PRIVATE -nostdlib -Wl,-e,main)\n",
    )?;
    let outcome = operation()?.execute(&unit, None).await?;
    let Database::Available(database) = &outcome.compile_database else {
        anyhow::bail!("{:?}", outcome.compile_database)
    };
    let context = database.for_image("app")?;
    assert_eq!(context.commands.len(), 2);
    assert_eq!(
        context
            .files
            .iter()
            .find(|file| file.path.ends_with("library.c"))
            .context("shared source")?
            .state,
        FileState::SharedIdentical
    );
    let recipe = fs::read_to_string(unit.source.join("CMakeLists.txt"))?;
    fs::write(
        unit.source.join("CMakeLists.txt"),
        format!("{recipe}\nset_target_properties(common PROPERTIES EXPORT_COMPILE_COMMANDS OFF)\n"),
    )?;
    let outcome = operation()?.execute(&unit, None).await?;
    let Database::Available(database) = &outcome.compile_database else {
        anyhow::bail!("{:?}", outcome.compile_database)
    };
    let context = database.for_image("app")?;
    assert!(matches!(
        context
            .files
            .iter()
            .find(|file| file.path.ends_with("library.c"))
            .context("shared source")?
            .state,
        FileState::Unavailable(_)
    ));
    assert_eq!(context.commands.len(), 1);
    Ok(())
}
