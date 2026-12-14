// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::{
    cmake_driver::{self, Operation},
    execution::OutputBuffer,
    external::{self, Artifact, Kind, Settings},
};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};

#[test]
fn original_builder_fixture() {
    let Ok(mode) = std::env::var("BKPT_EXTERNAL_FIXTURE") else {
        return;
    };
    fs::create_dir_all("build").unwrap();
    assert!(!std::path::Path::new("build/old.elf").exists());
    if mode == "fail" {
        std::process::exit(7);
    }
    if mode == "timeout" {
        std::thread::sleep(Duration::from_secs(10));
    }
    if mode == "mutate" {
        fs::write("main.c", "modified").unwrap();
    }
    if mode == "original" {
        fs::write(std::env::var("BKPT_EXTERNAL_ORIGINAL").unwrap(), "modified").unwrap();
    }
    if mode != "missing" {
        fs::write("build/cm7.elf", "cm7 fixture bytes").unwrap();
    }
    fs::write("build/cm4.elf", "cm4 fixture bytes").unwrap();
    if mode == "elf" {
        let mut bytes = vec![0u8; 52];
        bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
        bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
        bytes[18..20].copy_from_slice(&243u16.to_le_bytes());
        bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
        bytes[40..42].copy_from_slice(&52u16.to_le_bytes());
        fs::write("build/cm4.elf", bytes).unwrap();
    }
    println!("builder finished");
}

struct Fixture {
    _temporary: tempfile::TempDir,
    unit: external::Unit,
}
impl Fixture {
    fn new(mode: &str) -> Result<Self> {
        let temporary = tempfile::Builder::new()
            .prefix("BKPT original Ω spaces ")
            .tempdir()?;
        let source = temporary.path().join("source");
        fs::create_dir_all(source.join("build"))?;
        fs::write(source.join("build/old.elf"), "stale")?;
        fs::write(
            source.join("main.c"),
            "// SPDX-License-Identifier: GPL-3.0-or-later\n",
        )?;
        let executable = std::env::current_exe()?;
        let mut environment = bkpt_build::execution::base_environment();
        environment.insert("BKPT_EXTERNAL_FIXTURE".into(), mode.into());
        environment.insert(
            "BKPT_EXTERNAL_ORIGINAL".into(),
            source.join("main.c").to_string_lossy().into_owned(),
        );
        let tools = BTreeMap::from([(
            executable.clone(),
            cmake_driver::file_fingerprint(&executable)?,
        )]);
        let unit = external::Unit {
            source: source.canonicalize()?,
            build: temporary.path().join("cache"),
            executable,
            environment,
            tools,
            identity: "project/config/unit/host/windows".into(),
            settings: Settings {
                kind: Kind::Make,
                working_directory: ".".into(),
                output_directories: vec!["build".into()],
                artifacts: vec![
                    Artifact {
                        name: "cm7".into(),
                        path: "build/cm7.elf".into(),
                    },
                    Artifact {
                        name: "cm4".into(),
                        path: "build/cm4.elf".into(),
                    },
                ],
                arguments: vec![
                    "--exact".into(),
                    "original_builder_fixture".into(),
                    "--nocapture".into(),
                ],
                path_tools: vec![],
                environment: BTreeMap::new(),
                eclipse_projects: vec![],
                timeout_seconds: None,
            },
        };
        Ok(Self {
            _temporary: temporary,
            unit,
        })
    }
}
fn operation() -> Result<Operation> {
    Ok(Operation {
        worker: PathBuf::from(env!("CARGO_BIN_EXE_bkpt-build-worker")),
        cancelled: Arc::new(AtomicBool::new(false)),
        source_changed: Arc::new(AtomicBool::new(false)),
        output: Arc::new(Mutex::new(OutputBuffer::new(4096)?)),
        timeout: Duration::from_secs(10),
    })
}

#[tokio::test]
async fn project_output_folder_preserves_sources_and_is_not_reimported() -> Result<()> {
    let mut fixture = Fixture::new("success")?;
    fixture.unit.build = fixture.unit.source.join("build/bkpt");
    fs::write(
        fixture.unit.source.join("CMakeLists.txt"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\nproject(fixture)\n",
    )?;
    let first = fixture.unit.execute(&operation()?, Some(&[])).await?;
    assert_eq!(first.artifacts.len(), 2);
    for artifact in first.artifacts.values() {
        assert!(artifact.path.starts_with(&fixture.unit.build));
        artifact.verify()?;
    }
    assert!(
        !first
            .stage
            .as_ref()
            .unwrap()
            .tree
            .join("build/bkpt")
            .exists()
    );
    assert_eq!(
        bkpt_build::imports::inspect(&fixture.unit.source)?
            .recipes
            .len(),
        1
    );
    let second = fixture.unit.execute(&operation()?, Some(&[])).await?;
    assert_eq!(second.artifacts.len(), 2);
    assert!(first.artifacts["cm7"].verify().is_err());
    assert!(fixture.unit.source.join("build/old.elf").is_file());
    assert!(!fixture.unit.source.join("build/cm7.elf").exists());
    Ok(())
}

#[tokio::test]
async fn copies_build_two_images_and_expire_on_later_operations_and_source_changes() -> Result<()> {
    let fixture = Fixture::new("success")?;
    let inspected = fixture.unit.execute(&operation()?, None).await?;
    assert!(inspected.artifacts.is_empty());
    assert!(inspected.stage.is_none());
    assert_eq!(fs::read_dir(&fixture.unit.build)?.count(), 2);
    assert_eq!(inspected.targets, ["cm7", "cm4"]);
    let first = fixture.unit.execute(&operation()?, Some(&[])).await?;
    assert!(first.warnings.is_empty());
    assert_eq!(first.artifacts.len(), 2);
    assert_eq!(
        first.artifacts["cm7"].verified_bytes()?,
        b"cm7 fixture bytes"
    );
    assert!(
        first
            .stage
            .as_ref()
            .unwrap()
            .directory
            .join("build.log")
            .is_file()
    );
    let selected = fixture
        .unit
        .execute(&operation()?, Some(&["cm4".into()]))
        .await?;
    assert_eq!(selected.artifacts.len(), 1);
    assert!(first.artifacts["cm7"].verify().is_err());
    fs::write(fixture.unit.source.join("added.h"), "new")?;
    assert!(selected.artifacts["cm4"].verify().is_err());
    assert!(fixture.unit.source.join("build/old.elf").is_file());
    assert!(!fixture.unit.source.join("build/cm7.elf").exists());
    Ok(())
}

#[tokio::test]
async fn failures_mutations_missing_outputs_and_timeouts_never_qualify_images() -> Result<()> {
    for mode in ["fail", "missing", "original"] {
        let fixture = Fixture::new(mode)?;
        let result = fixture.unit.execute(&operation()?, Some(&[])).await;
        let error = format!("{:#}", result.unwrap_err());
        let expected = match mode {
            "fail" => "Exited(7)",
            "missing" => "Builder did not produce image cm7",
            _ => "Original source closure changed",
        };
        assert!(error.contains(expected), "{mode}: {error}");
    }
    let fixture = Fixture::new("mutate")?;
    let result = fixture.unit.execute(&operation()?, Some(&[])).await?;
    assert!(result.artifacts.is_empty());
    assert!(result.warnings[0].contains("main.c"));
    let mut fixture = Fixture::new("timeout")?;
    fixture.unit.settings.timeout_seconds = Some(1);
    let result = fixture.unit.execute(&operation()?, Some(&[])).await;
    assert!(format!("{:#}", result.unwrap_err()).contains("timeout=true"));
    Ok(())
}

#[tokio::test]
async fn source_scope_can_change_in_an_owned_cache_and_invalid_selections_are_passive() -> Result<()>
{
    let mut fixture = Fixture::new("success")?;
    assert!(
        fixture
            .unit
            .execute(&operation()?, Some(&["absent".into()]))
            .await
            .is_err()
    );
    assert!(!fixture.unit.build.exists());
    fixture.unit.execute(&operation()?, None).await?;
    let narrower = fixture.unit.source.join("subproject");
    fs::create_dir(&narrower)?;
    fixture.unit.source = narrower.canonicalize()?;
    fixture.unit.execute(&operation()?, None).await?;
    assert_eq!(fs::read_dir(&fixture.unit.build)?.count(), 2);
    Ok(())
}

#[tokio::test]
async fn layouts_check_unselected_units_other_configurations_and_planned_producers() -> Result<()> {
    use bkpt_build::{service, storage::WorkspaceSettings};
    use serde_json::json;
    for mode in ["unselected", "other", "planned"] {
        let mut fixture = Fixture::new("success")?;
        fixture.unit.settings.environment = fixture.unit.environment.clone();
        fs::create_dir(fixture.unit.source.join("generator"))?;
        let unit = json!({"id":"original","label":"Original","sourceRoot":".","provider":{"id":"external-build","schemaVersion":1,"settings":fixture.unit.settings}});
        let unused = json!({"id":"unused","label":"Unused","sourceRoot":"generator","provider":{"id":"external-build","schemaVersion":1,"settings":fixture.unit.settings}});
        let mut project: bkpt_build::BuildProject = serde_json::from_value(
            json!({"schemaVersion":1,"id":"layout","label":"Layout","processors":[{"id":"cpu","label":"CPU","architecture":"riscv"}],"images":[{"key":{"coreRole":"cpu","imageId":"app"},"label":"App"}],"configurations":[{"id":"default","label":"Default","units":[unit],"images":[{"image":{"coreRole":"cpu","imageId":"app"},"unit":"original","artifact":"cm4"}]}]}),
        )?;
        if mode == "other" {
            project.configurations.push(serde_json::from_value(
                json!({"id":"other","label":"Other","units":[unused],"images":[]}),
            )?);
        } else {
            project.configurations[0]
                .units
                .push(serde_json::from_value(unused)?);
        }
        let mut directories = json!({"default":{"original":fixture.unit.build}});
        let key = if mode == "other" { "other" } else { "default" };
        if directories.get(key).is_none() {
            directories[key] = json!({});
        }
        directories[key]["unused"] = json!(fixture.unit.source.join("foreign-build"));
        fs::create_dir(fixture.unit.source.join("foreign-build"))?;
        fs::write(
            fixture.unit.source.join("foreign-build/real-source.c"),
            "// SPDX-License-Identifier: GPL-3.0-or-later\n",
        )?;
        let local: bkpt_build::LocalBindings = serde_json::from_value(
            json!({"schemaVersion":1,"projectId":"layout","tools":{"builder":fixture.unit.executable},"buildDirectories":directories}),
        )?;
        WorkspaceSettings::load(&fixture.unit.source)?
            .save_build(&project, &local, None)?;
        let selected = if mode == "planned" {
            vec![]
        } else {
            vec![project.images[0].key.clone()]
        };
        let error = service::run_project(
            &fixture.unit.source,
            "default",
            &selected,
            false,
            &operation()?,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("contains project files or unowned outputs"),
            "{mode}: {error:#}"
        );
        assert!(!fixture.unit.build.exists());
        fs::remove_file(fixture.unit.source.join("foreign-build/real-source.c"))?;
        project.configurations[0].units[0].provider.settings["outputDirectories"] =
            json!(["build", "foreign-build"]);
        WorkspaceSettings::load(&fixture.unit.source)?
            .save_build(&project, &local, None)?;
        if mode == "planned" {
            let error = service::run_project(
                &fixture.unit.source,
                "default",
                &selected,
                false,
                &operation()?,
            )
            .await
            .unwrap_err();
            assert!(format!("{error:#}").contains("must build after planned unit unused"));
            project.configurations[0].units[0].depends_on = vec!["unused".into()];
            WorkspaceSettings::load(&fixture.unit.source)?
                .save_build(&project, &local, None)?;
        }
        let result = service::run_project(
            &fixture.unit.source,
            "default",
            &selected,
            false,
            &operation()?,
        )
        .await?;
        assert!(result.failure.is_none(), "{mode}: {:?}", result.failure);
    }
    Ok(())
}

#[test]
fn original_builder_contract_requires_fresh_explicit_outputs_and_ordered_tools() -> Result<()> {
    let fixture = Fixture::new("success")?;
    fixture.unit.settings.validate()?;
    for patch in [
        serde_json::json!({"outputDirectories":[]}),
        serde_json::json!({"artifacts":[{"name":"app","path":"main.c"}]}),
        serde_json::json!({"environment":{"PATH":"ambient"}}),
        serde_json::json!({"pathTools":["compiler_c","compiler_c"]}),
        serde_json::json!({"workingDirectory":"../escape"}),
    ] {
        let mut value = serde_json::to_value(&fixture.unit.settings)?;
        value
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(
            serde_json::from_value::<Settings>(value)?
                .validate()
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "Requires explicit CMake, Ninja and ARM GCC paths; no hardware"]
async fn mixed_cmake_and_original_units_keep_image_identity_and_settings_guards() -> Result<()> {
    use bkpt_build::{service, storage::WorkspaceSettings};
    use serde_json::json;
    let mut fixture = Fixture::new("elf")?;
    fs::write(
        fixture.unit.source.join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\nint main(void) { return 0; }\n",
    )?;
    fs::write(
        fixture.unit.source.join("CMakeLists.txt"),
        "# SPDX-License-Identifier: GPL-3.0-or-later\ncmake_minimum_required(VERSION 3.31)\nproject(Mixed C)\nadd_executable(firmware main.c)\ntarget_link_options(firmware PRIVATE -nostdlib -Wl,-e,main)\n",
    )?;
    fixture.unit.settings.environment = fixture.unit.environment.clone();
    let project: bkpt_build::BuildProject = serde_json::from_value(json!({
        "schemaVersion":1,"id":"mixed","label":"Mixed builder fixture",
        "processors":[{"id":"arm","label":"ARM","architecture":"arm"},{"id":"riscv","label":"RISC-V","architecture":"riscv"}],
        "images":[{"key":{"coreRole":"arm","imageId":"app"},"label":"ARM app"},{"key":{"coreRole":"riscv","imageId":"app"},"label":"RISC-V app"}],
        "configurations":[{"id":"default","label":"Mixed","units":[
            {"id":"cmake","label":"CMake image","sourceRoot":".","provider":{"id":"cmake","schemaVersion":1,"settings":{"generator":"Ninja","cacheVariables":{"CMAKE_SYSTEM_NAME":"Generic","CMAKE_TRY_COMPILE_TARGET_TYPE":"STATIC_LIBRARY"}}}},
            {"id":"original","label":"Original image","sourceRoot":".","dependsOn":["cmake"],"provider":{"id":"external-build","schemaVersion":1,"settings":fixture.unit.settings}}
        ],"images":[{"image":{"coreRole":"arm","imageId":"app"},"unit":"cmake","artifact":"firmware"},{"image":{"coreRole":"riscv","imageId":"app"},"unit":"original","artifact":"cm4"}]}]
    }))?;
    let local: bkpt_build::LocalBindings = serde_json::from_value(
        json!({"schemaVersion":1,"projectId":"mixed",
            "tools":{"cmake":std::env::var("BKPT_TEST_CMAKE")?,"ninja":std::env::var("BKPT_TEST_NINJA")?,"default/cmake/compiler_c":std::env::var("BKPT_TEST_ARM_GCC")?,"default/original/builder":fixture.unit.executable},
            "buildDirectories":{"default":{"cmake":fixture._temporary.path().join("cmake-build"),"original":fixture.unit.build}}
        }),
    )?;
    WorkspaceSettings::load(&fixture.unit.source)?
        .save_build(&project, &local, None)?;
    let outcome = service::run_project(
        &fixture.unit.source,
        "default",
        &project
            .images
            .iter()
            .map(|image| image.key.clone())
            .collect::<Vec<_>>(),
        true,
        &operation()?,
    )
    .await?;
    assert!(outcome.failure.is_none(), "{:?}", outcome.failure);
    assert!(outcome.units["cmake"].cmake().is_some());
    assert!(outcome.units["original"].cmake().is_none());
    assert_eq!(outcome.units["original"].artifacts.len(), 1);
    outcome.units["cmake"].artifacts["firmware"].verify()?;
    outcome.units["original"].artifacts["cm4"].verify()?;
    let keys = project
        .images
        .iter()
        .map(|image| image.key.clone())
        .collect::<Vec<_>>();
    let prepared = bkpt_build::handoff::PreparedImages::prepare(
        &project,
        &outcome,
        &keys,
        &fixture._temporary.path().join("launches"),
        &AtomicBool::new(false),
    )?;
    assert_eq!(prepared.images().len(), 2);
    prepared.verify(&AtomicBool::new(false))?;
    let path = fixture.unit.source.join(".bkpt/bkpt.json");
    let mut bytes = fs::read(&path)?;
    bytes.push(b'\n');
    fs::write(path, bytes)?;
    assert!(
        outcome.units["cmake"].artifacts["firmware"]
            .verify()
            .is_err()
    );
    assert!(outcome.units["original"].artifacts["cm4"].verify().is_err());
    Ok(())
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn eclipse_selectors_and_new_metadata_folder_are_checked_without_a_board() -> Result<()> {
    let mut fixture = Fixture::new("success")?;
    fs::create_dir(fixture.unit.source.join("core"))?;
    fs::write(
        fixture.unit.source.join("core/.project"),
        "<projectDescription><name>App</name></projectDescription>",
    )?;
    fs::write(
        fixture.unit.source.join("core/.cproject"),
        "<cproject><cconfiguration id='debug'><storageModule moduleId='org.eclipse.cdt.core.settings' name='Debug'/><builder managedBuildOn='true'/></cconfiguration></cproject>",
    )?;
    fixture.unit.executable = PathBuf::from(env!("CARGO_BIN_EXE_bkpt-original-fixture"));
    fixture.unit.tools = BTreeMap::from([(
        fixture.unit.executable.clone(),
        cmake_driver::file_fingerprint(&fixture.unit.executable)?,
    )]);
    fixture.unit.settings.kind = Kind::Stm32cubeide;
    fixture.unit.settings.arguments.clear();
    fixture.unit.settings.artifacts = vec![Artifact {
        name: "app".into(),
        path: "core/Debug/App.elf".into(),
    }];
    fixture
        .unit
        .settings
        .output_directories
        .push("core/Debug".into());
    fixture.unit.settings.eclipse_projects = vec![external::EclipseProject {
        path: "core".into(),
        name: "App".into(),
        configuration: "Debug".into(),
    }];
    let outcome = fixture.unit.execute(&operation()?, Some(&[])).await?;
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    assert_eq!(outcome.changes.files.len(), 2);
    outcome.artifacts["app"].verify()?;
    fixture
        .unit
        .environment
        .insert("BKPT_ORIGINAL_FIXTURE_MODE".into(), "prefix".into());
    let error = fixture
        .unit
        .execute(&operation()?, Some(&[]))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("did not report building the requested configuration"));
    assert!(outcome.artifacts["app"].verify().is_err());
    fs::write(
        fixture.unit.source.join("core/.cproject"),
        "<cproject><cconfiguration id='debug'><storageModule moduleId='org.eclipse.cdt.core.settings' name='Debug'/><builder managedBuildOn='false'/></cconfiguration></cproject>",
    )?;
    let error = fixture
        .unit
        .execute(&operation()?, Some(&[]))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("does not use its managed builder"));
    Ok(())
}
