// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result};
use bkpt_build::{
    cmake_driver::{CmakeUnit, Operation},
    execution::{self, OutputBuffer},
    native_cmake::Settings,
};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};

#[tokio::test]
#[ignore = "Requires explicit CMake/Ninja/ARM GCC paths; generated recipes and images are disposable"]
async fn native_exclusions_per_target_source_flags_and_option_groups_reach_the_compiler()
-> Result<()> {
    let temporary = tempfile::Builder::new()
        .prefix("BKPT native recipes ")
        .tempdir()?;
    let root = temporary
        .path()
        .join("original project with a longer folder name for compiler paths");
    let build = root.join("build");
    let stage = build.clone();
    fs::create_dir(&root)?;
    let sdk = temporary.path().join("external SDK headers");
    fs::create_dir(&sdk)?;
    let override_sdk = temporary.path().join("SDK overrides");
    fs::create_dir(&override_sdk)?;
    let header = "// SPDX-License-Identifier: GPL-3.0-or-later\n#define SDK_VALUE 42\n";
    fs::write(sdk.join("sdk.h"), header)?;
    fs::write(
        sdk.join("old.h"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#define OLD_VALUE 1\n",
    )?;
    fs::write(
        sdk.join("sensor.h"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#define SENSOR_VALUE 2\n",
    )?;
    fs::write(
        root.join("legacy.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#include <old.h>\nint legacy(void) { return OLD_VALUE; }\n",
    )?;
    fs::write(
        root.join("sensor.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#include <sensor.h>\nint sensor(void) { return SENSOR_VALUE; }\n",
    )?;
    fs::create_dir(&stage)?;
    fs::create_dir(root.join("Debug"))?;
    fs::write(
        root.join("Debug/excluded.o"),
        "not an object; must never reach linker",
    )?;
    fs::write(
        root.join("Debug/excluded.obj"),
        "not an object; must never reach linker",
    )?;
    fs::create_dir(root.join("foreign-build"))?;
    fs::write(root.join("foreign-build/CMakeCache.txt"), "foreign cache")?;
    fs::write(
        root.join("foreign-build/compiler-id.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#error foreign build must not be scanned",
    )?;
    fs::write(
        root.join("marker.S"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n.syntax unified\n.thumb\n.text\n.global marker\n.thumb_func\nmarker:\n bx lr\n",
    )?;
    fs::write(
        root.join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#include <sdk.h>\n#if FILE_VALUE != TARGET_VALUE || !defined(FIRST) || !defined(SECOND) || SDK_VALUE != 42\n#error per target source flags or option groups were lost\n#endif\nint main(void) { return FILE_VALUE; }\n",
    )?;
    fs::write(
        root.join("excluded.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#error excluded source reached compiler\n",
    )?;
    fs::write(
        root.join("first's header.h"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#define FIRST 1\n",
    )?;
    fs::write(
        root.join("second header.h"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\n#define SECOND 1\n",
    )?;
    fs::write(
        root.join("linker-input.txt"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\ninput revision 1\n",
    )?;
    fs::create_dir(root.join("linker scripts"))?;
    for core in [4, 7] {
        fs::write(
            root.join(format!("linker scripts/core{core}.ld")),
            format!(
                "/* SPDX-License-Identifier: GPL-3.0-or-later */\nENTRY(main)\nSECTIONS {{ . = 0x08{core}00000; .text : {{ *(.text*) }} .data : {{ *(.data*) }} .bss : {{ *(.bss*) *(COMMON) }} }}\n"
            ),
        )?;
    }
    let mut settings: Settings = serde_json::from_value(
        serde_json::json!({"cmake":{"generator":"Ninja"}, "targets": ([4, 7].map(|core| serde_json::json!({
                "name":format!("cm{core}"),"kind":"executable","sources":{"folders":["."],"rules":{"excluded.c":false},"fileOptions":{"main.c":[format!("-DFILE_VALUE={core}")]}},
            "defines":[format!("TARGET_VALUE={core}")],"compileOptions":[[format!("-mcpu=cortex-m{core}"),"-mthumb"],["-include","${projectDir}/first's header.h"],["-include","${projectDir}/second header.h"]],
                "linkOptions":[[format!("-mcpu=cortex-m{core}"),"-mthumb"],["-nostdlib"],["-Wl,-e,main"]],"linkerScript":format!("linker scripts/core{core}.ld"),"linkerInputs":["linker-input.txt"],"artifactSuffix":".elf"
        })))}),
    )?;
    settings.include_bindings.insert("sdk".into(), sdk.clone());
    settings.targets[0]
        .sources
        .rules
        .insert("sensor.c".into(), false);
    settings
        .include_bindings
        .insert("overrides".into(), override_sdk.clone());
    for target in &mut settings.targets {
        target
            .include_directories
            .push(bkpt_build::includes::Directory::Qualified {
                root: Some("overrides".into()),
                path: ".".into(),
                system: false,
            });
    }
    for target in &mut settings.targets {
        target
            .include_directories
            .push(bkpt_build::includes::Directory::Qualified {
                root: Some("sdk".into()),
                path: ".".into(),
                system: false,
            });
    }
    let prepared = settings.prepare(&root, &build, std::slice::from_ref(&build))?;
    assert!(prepared.files["CMakeLists.txt"].contains("LANGUAGES C ASM"));
    let mut cmake_settings = settings.cmake.clone();
    for (key, value) in [
        ("CMAKE_C_COMPILER", std::env::var("BKPT_TEST_ARM_GCC")?),
        ("CMAKE_MAKE_PROGRAM", std::env::var("BKPT_TEST_NINJA")?),
        ("CMAKE_SYSTEM_NAME", "Generic".into()),
        ("CMAKE_TRY_COMPILE_TARGET_TYPE", "STATIC_LIBRARY".into()),
    ] {
        cmake_settings.cache_variables.insert(key.into(), value);
    }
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
    let mut unit = CmakeUnit {
        source: root.clone(),
        build,
        cmake: PathBuf::from(std::env::var_os("BKPT_TEST_CMAKE").context("CMake")?),
        environment,
        settings: cmake_settings,
        identity: "native-test".into(),
        tool_source: None,
    };
    let recipe = prepared.stage(&stage, &unit)?;
    unit.source = recipe.source.clone();
    assert_eq!(unit.source, unit.build.canonicalize()?.join("bkpt-recipe"));
    assert_eq!(bkpt_build::imports::inspect(&root)?.recipes.len(), 0);
    let competing = settings.prepare(&root, &unit.build, std::slice::from_ref(&unit.build))?;
    assert!(competing.stage(&stage, &unit).is_err());
    let operation = Operation {
        worker: PathBuf::from(env!("CARGO_BIN_EXE_bkpt-build-worker")),
        cancelled: Arc::new(AtomicBool::new(false)),
        source_changed: Arc::new(AtomicBool::new(false)),
        output: Arc::new(Mutex::new(OutputBuffer::new(1024 * 1024)?)),
        timeout: Duration::from_secs(30),
    };
    let output = operation
        .execute_native(&unit, Some(&["cm4".into(), "cm7".into()]), &recipe)
        .await
        .with_context(|| {
            operation
                .output
                .lock()
                .expect("test output")
                .chunks()
                .iter()
                .map(|chunk| String::from_utf8_lossy(&chunk.bytes))
                .collect::<String>()
        })?;
    recipe.prepared.verify_snapshot(&output.snapshot)?;
    assert_eq!(output.artifacts.len(), 2);
    for core in [4u32, 7] {
        let bytes = fs::read(&output.artifacts[&format!("cm{core}")].path)?;
        let entry = u32::from_le_bytes(bytes[24..28].try_into()?);
        assert!((entry & !1) >= 0x08000000 + core * 0x100000);
        assert!((entry & !1) < 0x08010000 + core * 0x100000);
    }
    for artifact in output.artifacts.values() {
        assert!(artifact.path.starts_with(unit.build.canonicalize()?));
        artifact.verify()?;
    }
    fs::write(sdk.join("sdk.h"), header.replace("42", "43"))?;
    assert!(
        output.artifacts["cm4"].verify().is_err(),
        "external header change must invalidate the image without an Explorer watcher"
    );
    fs::write(sdk.join("sdk.h"), header)?;
    output.artifacts["cm4"].verify()?;
    fs::write(override_sdk.join("sdk.h"), header)?;
    assert!(
        output.artifacts["cm4"].verify().is_err(),
        "new headers earlier in the search order must invalidate the image"
    );
    fs::remove_file(override_sdk.join("sdk.h"))?;
    output.artifacts["cm4"].verify()?;
    assert!(root.join("excluded.c").is_file());
    assert!(!root.join("CMakeLists.txt").exists());
    fs::write(
        root.join("added.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\nint added(void) { return 0; }\n",
    )?;
    assert!(recipe.prepared.verify_inputs().is_err());
    assert!(output.artifacts["cm4"].verify().is_err());
    fs::remove_file(root.join("added.c"))?;
    fs::write(
        root.join("linker-input.txt"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\ninput revision 2\n",
    )?;
    assert!(output.artifacts["cm4"].verify().is_err());
    drop(recipe);
    for target in &mut settings.targets {
        target.sources.rules.insert("legacy.c".into(), false);
    }
    fs::remove_file(sdk.join("old.h"))?;
    fs::remove_file(sdk.join("sensor.h"))?;
    unit.source = root.clone();
    let next = settings
        .prepare(&root, &unit.build, std::slice::from_ref(&unit.build))?
        .stage(&stage, &unit)?;
    unit.source = next.source.clone();
    let selected = operation.execute_native(&unit, Some(&["cm4".into()]), &next).await.context("Dead Ninja records and the unselected image's missing header must not block this image")?;
    selected.artifacts["cm4"].verify()?;
    Ok(())
}

#[test]
fn output_names_are_versioned_and_cannot_escape_the_build_folder() -> Result<()> {
    let mut provider: bkpt_build::Provider = serde_json::from_value(serde_json::json!({
        "id":"native-cmake","schemaVersion":3,"settings":{"targets":[{"name":"application","outputName":"Radio application","kind":"executable","sources":{"files":["main.c"]}}]}
    }))?;
    assert!(Settings::from_provider(&provider).is_err());
    provider.schema_version = 4;
    assert_eq!(Settings::from_provider(&provider)?.targets[0].output_name.as_deref(), Some("Radio application"));
    for invalid in ["../escape", "folder/file", "folder\\file", "", "..", "app;other", "$<CONFIG>", "CON", "NUL.elf", "LPT1"] {
        provider.settings["targets"][0]["outputName"] = invalid.into();
        assert!(Settings::from_provider(&provider).is_err(), "{invalid}");
    }
    provider.settings["targets"][0]["outputName"] = "Rádio 控制".into();
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("source");
    let build = temporary.path().join("build");
    fs::create_dir(&root)?;
    fs::write(root.join("main.c"), "// SPDX-License-Identifier: GPL-3.0-or-later\nint main(void) { return 0; }")?;
    let prepared = Settings::from_provider(&provider)?.prepare(&root, &build, std::slice::from_ref(&build))?;
    assert!(prepared.files.values().any(|script| script.contains("Rádio 控制")));
    Ok(())
}

#[test]
fn native_settings_reject_silent_cmake_list_and_expression_semantics() -> Result<()> {
    let mut settings: serde_json::Value = serde_json::json!({"targets":[{"name":"firmware","kind":"executable","sources":{"files":["main.c"]},"defines":["A;B"]}]});
    assert!(
        serde_json::from_value::<Settings>(settings.clone())?
            .validate()
            .is_err()
    );
    settings["targets"][0]["defines"] = serde_json::json!(["$<CONFIG:Debug>"]);
    assert!(
        serde_json::from_value::<Settings>(settings)?
            .validate()
            .is_err()
    );
    Ok(())
}

#[test]
fn selected_linker_script_is_versioned_and_cannot_conflict_with_manual_flags() -> Result<()> {
    let mut provider: bkpt_build::Provider = serde_json::from_value(serde_json::json!({
        "id":"native-cmake","schemaVersion":1,"settings":{"targets":[{"name":"firmware","kind":"executable","sources":{"files":["main.c"]}}]}
    }))?;
    assert!(Settings::from_provider(&provider).is_ok());
    provider.settings["targets"][0]["linkerScript"] = "board.ld".into();
    assert!(Settings::from_provider(&provider).is_err());
    provider.schema_version = 2;
    assert!(Settings::from_provider(&provider).is_ok());
    for flags in [
        serde_json::json!([["-T", "other.ld"]]),
        serde_json::json!([["-Wl,-Tother.ld"]]),
        serde_json::json!([["--script=other.ld"]]),
    ] {
        provider.settings["targets"][0]["linkOptions"] = flags;
        assert!(Settings::from_provider(&provider).is_err());
    }
    provider.settings["targets"][0]["linkOptions"] = serde_json::json!([]);
    provider.settings["targets"][0]["linkerScript"] = "../outside.ld".into();
    assert!(Settings::from_provider(&provider).is_err());
    provider.schema_version = 3;
    assert!(Settings::from_provider(&provider).is_err());
    Ok(())
}

#[test]
fn linker_selection_generates_link_options_and_keeps_original_files_unchanged() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("project");
    let build = root.join("build");
    fs::create_dir_all(root.join("board's scripts"))?;
    fs::write(
        root.join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\nint main(void) { return 0; }\n",
    )?;
    let script = b"/* SPDX-License-Identifier: GPL-3.0-or-later */\nSECTIONS {}\n";
    fs::write(root.join("board's scripts/flash.ld"), script)?;
    let settings: Settings = serde_json::from_value(
        serde_json::json!({"targets":[{"name":"firmware","kind":"executable","sources":{"folders":["."],"rules":{".":false,"main.c":true}},"linkerScript":"board's scripts/flash.ld"}]}),
    )?;
    let generated = settings.prepare(&root, &build, std::slice::from_ref(&build))?;
    let recipe = generated.files.values().cloned().collect::<String>();
    assert!(
        recipe.contains("target_link_options")
            && recipe.contains("-T")
            && recipe.contains("target_link_directories")
    );
    assert!(recipe.contains("LINK_DEPENDS"));
    assert_eq!(fs::read(root.join("board's scripts/flash.ld"))?, script);
    assert!(!root.join("CMakeLists.txt").exists());
    fs::remove_file(root.join("board's scripts/flash.ld"))?;
    assert!(
        settings
            .prepare(&root, &build, std::slice::from_ref(&build))
            .is_err()
    );
    Ok(())
}

#[test]
#[ignore = "Creates a disposable 17,000-file SDK tree to exercise multi-target inventory budgets"]
fn duplicated_targets_share_large_tree_scans() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("sources");
    let build = temporary.path().join("build");
    fs::create_dir(&root)?;
    fs::write(
        root.join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\nint main(void) {return 0;}\n",
    )?;
    fs::create_dir(root.join("sdk"))?;
    for index in 0..17000 {
        fs::write(
            root.join(format!("sdk/header{index}.h")),
            "// SPDX-License-Identifier: GPL-3.0-or-later\n",
        )?;
    }
    let settings: Settings = serde_json::from_value(
        serde_json::json!({"targets":(["first","second"].map(|name| serde_json::json!({"name":name,"kind":"executable","sources":{"folders":["."]}})))}),
    )?;
    let prepared = settings.prepare(&root, &build, std::slice::from_ref(&build))?;
    assert_eq!(prepared.resources["first"].len(), 17001);
    assert_eq!(prepared.resources["second"].len(), 17001);
    assert!(
        !prepared
            .files
            .values()
            .any(|script| script.contains("header16999.h"))
    );
    Ok(())
}
