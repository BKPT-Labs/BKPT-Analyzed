// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(feature = "test-support")]

use anyhow::Result;
use bkpt_build::{
    Provider,
    cmake_driver::{CmakeSettings, CmakeUnit, Operation},
    cubecli,
    execution::OutputBuffer,
};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};

fn operation() -> Operation {
    Operation {
        worker: PathBuf::from(env!("CARGO_BIN_EXE_bkpt-build-worker")),
        cancelled: Arc::new(AtomicBool::new(false)),
        source_changed: Arc::new(AtomicBool::new(false)),
        output: Arc::new(Mutex::new(OutputBuffer::new(1024 * 1024).unwrap())),
        timeout: Duration::from_secs(15),
    }
}

fn settings(version: Option<&str>) -> cubecli::Settings {
    serde_json::from_value(
        json!({"contextRoot":".","commands":{"cmake":{"name":"cmake","version":version}}}),
    )
    .unwrap()
}

fn fixture(root: &Path, mode: &str) -> Result<()> {
    let cmake = root.join(if cfg!(windows) { "cmake.exe" } else { "cmake" });
    fs::write(&cmake, b"fixture executable")?;
    fs::write(
        root.join("cube-fixture.json"),
        serde_json::to_vec(&json!({"mode":mode,"cmake":cmake}))?,
    )?;
    Ok(())
}

fn wrapper() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_bkpt-cube-fixture"))
}

#[test]
fn tool_source_requires_new_schema_and_portable_explicit_roles() -> Result<()> {
    let provider = |settings| Provider {
        id: "stm32cube".into(),
        schema_version: 1,
        settings,
        extra: Default::default(),
    };
    let good = serde_json::to_value(settings(Some("4.0.1+st.3")))?
        .as_object()
        .unwrap()
        .clone();
    cubecli::Settings::from_provider(&provider(good.clone()))?;
    for (key, bad) in [
        ("contextRoot", json!("../outside")),
        ("commands", json!({"cmake":{"name":"mx"}})),
        ("commands", json!({"cmake":{"name":"cmake","version":"^4"}})),
        ("compilers", json!({"C":"/usr/bin/gcc"})),
    ] {
        let mut value = good.clone();
        value.insert(key.into(), bad);
        assert!(cubecli::Settings::from_provider(&provider(value)).is_err());
    }
    let mut project = bkpt_build::service::new_cmake_project("Cube", "arm")?;
    project.configurations[0].units[0].tool_source = Some(provider(good));
    assert!(
        project
            .validate()
            .unwrap_err()
            .to_string()
            .contains("version 3")
    );
    project.schema_version = 3;
    project.validate()?;
    let encoded = serde_json::to_value(&project)?;
    assert_eq!(
        serde_json::from_value::<bkpt_build::BuildProject>(encoded)?,
        project
    );
    Ok(())
}

#[tokio::test]
async fn resolver_preserves_environment_and_rejects_unqualified_or_changed_tools() -> Result<()> {
    let root = tempfile::tempdir()?;
    fixture(root.path(), "")?;
    let resolved = cubecli::inspect(
        root.path(),
        &wrapper(),
        &settings(Some("4.0.1+st.3")),
        &operation(),
    )
    .await?;
    assert_eq!(resolved.commands["cmake"].command.len(), 1);
    assert!(
        resolved
            .inspection_command("cmake")?
            .windows(2)
            .any(|pair| pair == ["--with", "4.0.1+st.3"])
    );
    assert!(
        resolved.environment["PATH"]
            .starts_with(&root.path().canonicalize()?.to_string_lossy().to_string())
    );
    resolved.verify_resolution(&operation()).await?;
    fs::write(resolved.executable("cmake")?, b"replacement")?;
    assert!(resolved.verify().is_err());
    for mode in [
        "malformed",
        "indirection",
        "host-environment",
        "duplicate",
        "metadata-change",
        "failure",
    ] {
        let root = tempfile::tempdir()?;
        fixture(root.path(), mode)?;
        assert!(
            cubecli::inspect(
                root.path(),
                &wrapper(),
                &settings(Some("4.0.1+st.3")),
                &operation()
            )
            .await
            .is_err(),
            "{mode}"
        );
    }
    let root = tempfile::tempdir()?;
    fixture(root.path(), "resolution-change")?;
    let resolved = cubecli::inspect(
        root.path(),
        &wrapper(),
        &settings(Some("4.0.1+st.3")),
        &operation(),
    )
    .await?;
    assert!(resolved.verify_resolution(&operation()).await.is_err());
    Ok(())
}

#[tokio::test]
async fn missing_locks_ancestor_context_timeouts_and_cancel_do_not_fall_back() -> Result<()> {
    let root = tempfile::tempdir()?;
    fixture(root.path(), "")?;
    assert!(
        cubecli::inspect(root.path(), &wrapper(), &settings(None), &operation())
            .await
            .is_err()
    );
    fs::create_dir(root.path().join(".settings"))?;
    fs::write(root.path().join(".settings/bundles.store.json"), b"{}")?;
    assert!(
        cubecli::inspect(
            root.path(),
            &wrapper(),
            &settings(Some("4.0.1+st.3")),
            &operation()
        )
        .await
        .is_err()
    );
    let child = root.path().join("child");
    fs::create_dir(&child)?;
    fixture(&child, "")?;
    assert!(
        cubecli::inspect(
            &child,
            &wrapper(),
            &settings(Some("4.0.1+st.3")),
            &operation()
        )
        .await
        .is_err()
    );
    let root = tempfile::tempdir()?;
    fixture(root.path(), "timeout")?;
    let mut operation = operation();
    operation.timeout = Duration::from_millis(250);
    let error = cubecli::inspect(
        root.path(),
        &wrapper(),
        &settings(Some("4.0.1+st.3")),
        &operation,
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("timed out=true"));
    operation
        .cancelled
        .store(true, std::sync::atomic::Ordering::Release);
    assert!(
        cubecli::inspect(
            root.path(),
            &wrapper(),
            &settings(Some("4.0.1+st.3")),
            &operation
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn platform_locks_cover_exact_requirements_and_ignore_foreign_installs() -> Result<()> {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    let platform = format!("{}-{os}", std::env::consts::ARCH);
    for mode in [
        "valid",
        "foreign",
        "stale",
        "duplicate",
        "missing-install",
        "wrong-platform",
        "wrong-reply",
    ] {
        let root = tempfile::tempdir()?;
        fixture(root.path(), "")?;
        fs::create_dir(root.path().join(".settings"))?;
        let required = json!([{"name":"cmake","version":"4.0.1+st.3"}]);
        let mut locked = json!([{"name":"cmake","version":"4.0.1+st.3","platform":platform,"selected_by":required}]);
        let mut reply = json!([{"name":"cmake","version":"4.0.1+st.3","platform":platform,"is_installed":true}]);
        match mode {
            "foreign" => {
                let mut foreign = locked[0].clone();
                foreign["platform"] = json!("other-platform");
                locked.as_array_mut().unwrap().push(foreign);
                let mut foreign = reply[0].clone();
                foreign["platform"] = json!("other-platform");
                foreign["is_installed"] = json!(false);
                reply.as_array_mut().unwrap().push(foreign);
            }
            "stale" => locked[0]["selected_by"][0]["version"] = json!("3.0.0"),
            "duplicate" => {
                let mut second = locked[0].clone();
                second["platform"] = json!("all");
                locked.as_array_mut().unwrap().push(second);
                let mut second = reply[0].clone();
                second["platform"] = json!("all");
                reply.as_array_mut().unwrap().push(second);
            }
            "missing-install" => reply[0]["is_installed"] = json!(false),
            "wrong-platform" => {
                locked[0]["platform"] = json!("other-platform");
                reply[0]["platform"] = json!("other-platform");
            }
            "wrong-reply" => reply[0]["version"] = json!("1.0.0"),
            _ => {}
        }
        fs::write(
            root.path().join(".settings/bundles.store.json"),
            serde_json::to_vec(&json!({"bundles":required}))?,
        )?;
        fs::write(
            root.path().join(".settings/bundles-lock.store.json"),
            serde_json::to_vec(&json!({"resolved":locked}))?,
        )?;
        let config_path = root.path().join("cube-fixture.json");
        let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&config_path)?)?;
        config["project"] = json!({"user_bundles":required,"resolved_bundles":reply});
        fs::write(&config_path, serde_json::to_vec(&config)?)?;
        let result = cubecli::inspect(root.path(), &wrapper(), &settings(None), &operation()).await;
        if matches!(mode, "valid" | "foreign") {
            let resolved = result?;
            assert!(
                !resolved
                    .inspection_command("cmake")?
                    .iter()
                    .any(|argument| argument == "--with")
            );
        } else {
            assert!(result.is_err(), "{mode}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn eclipse_preferences_are_not_a_cube_ancestor_project() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::create_dir(root.path().join(".settings"))?;
    fs::write(
        root.path().join(".settings/eclipse.prefs"),
        b"eclipse.preferences.version=1",
    )?;
    let child = root.path().join("CM7");
    fs::create_dir(&child)?;
    fixture(&child, "")?;
    cubecli::inspect(
        &child,
        &wrapper(),
        &settings(Some("4.0.1+st.3")),
        &operation(),
    )
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "Requires explicitly selected installed CubeCLI and a copied requirements/lock fixture; never installs tools"]
async fn real_cube_locked_compiler_build_preserves_dependency_files_and_expires_receipts()
-> Result<()> {
    let wrapper = PathBuf::from(std::env::var("BKPT_TEST_CUBE")?);
    let context = PathBuf::from(std::env::var("BKPT_TEST_CUBE_CONTEXT")?);
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("project");
    fs::create_dir_all(root.join(".settings"))?;
    for name in ["bundles.store.json", "bundles-lock.store.json"] {
        fs::copy(
            context.join(".settings").join(name),
            root.join(".settings").join(name),
        )?;
    }
    fs::write(
        root.join("CMakeLists.txt"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\ncmake_minimum_required(VERSION 3.31)\nset(CMAKE_SYSTEM_NAME Generic)\nset(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)\nproject(cube C)\nadd_executable(app main.c)\ntarget_link_options(app PRIVATE -nostdlib -Wl,-e,main)\n",
    )?;
    fs::write(
        root.join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\nint main(void) {return 0;}\n",
    )?;
    let settings = serde_json::from_value(
        json!({"contextRoot":".","commands":{"cmake":{"name":"cmake"},"ninja":{"name":"ninja"}},"compilers":{"C":"arm-none-eabi-gcc"}}),
    )?;
    let operation = operation();
    let tools = Arc::new(cubecli::inspect(&root, &wrapper, &settings, &operation).await?);
    let mut cache_variables = std::collections::BTreeMap::new();
    cache_variables.insert(
        "CMAKE_C_COMPILER".into(),
        tools.compilers["C"]
            .to_string_lossy()
            .trim_start_matches("\\\\?\\")
            .replace('\\', "/"),
    );
    cache_variables.insert(
        "CMAKE_MAKE_PROGRAM".into(),
        tools
            .executable("ninja")?
            .to_string_lossy()
            .trim_start_matches("\\\\?\\")
            .replace('\\', "/"),
    );
    let unit = CmakeUnit {
        source: root.clone(),
        build: temporary.path().join("build"),
        cmake: tools.executable("cmake")?,
        environment: tools.environment.clone(),
        settings: CmakeSettings {
            generator: Some("Ninja".into()),
            cache_variables,
            ..Default::default()
        },
        identity: "cube-fixture".into(),
        tool_source: Some(tools.clone()),
    };
    let result = operation.execute(&unit, Some(&["app".into()])).await?;
    result.artifacts["app"].verify()?;
    tools.verify_resolution(&operation).await?;
    let other_ninja = temporary
        .path()
        .join(if cfg!(windows) { "ninja.exe" } else { "ninja" });
    fs::copy(tools.executable("ninja")?, &other_ninja)?;
    let cmake_path = |path: &Path| {
        path.to_string_lossy()
            .trim_start_matches("\\\\?\\")
            .replace('\\', "/")
    };
    fs::write(
        root.join("CMakePresets.json"),
        serde_json::to_vec(
            &json!({"version":3,"configurePresets":[{"name":"outside-tool","generator":"Ninja","cacheVariables":{"CMAKE_MAKE_PROGRAM":cmake_path(&other_ninja)}}]}),
        )?,
    )?;
    let mut wrong = unit.clone();
    wrong.build = temporary.path().join("wrong-ninja");
    wrong.settings.configure_preset = Some("outside-tool".into());
    wrong.settings.generator = None;
    wrong.settings.cache_variables.remove("CMAKE_MAKE_PROGRAM");
    let error = operation
        .execute(&wrong, Some(&["app".into()]))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("Configured Ninja differs"),
        "{error:#}"
    );
    let other_compiler = PathBuf::from(std::env::var("BKPT_TEST_ARM_GCC")?);
    if other_compiler.canonicalize()? != tools.compilers["C"] {
        let mut wrong = unit.clone();
        wrong.build = temporary.path().join("wrong-compiler");
        wrong
            .settings
            .cache_variables
            .insert("CMAKE_C_COMPILER".into(), cmake_path(&other_compiler));
        let error = operation
            .execute(&wrong, Some(&["app".into()]))
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("compiler differs"),
            "{error:#}"
        );
    }
    for name in ["bundles.store.json", "bundles-lock.store.json"] {
        assert_eq!(
            fs::read(context.join(".settings").join(name))?,
            fs::read(root.join(".settings").join(name))?
        );
    }
    fs::write(root.join(".settings/bundles-lock.store.json"), b"{}")?;
    assert!(result.artifacts["app"].verify().is_err());
    Ok(())
}
