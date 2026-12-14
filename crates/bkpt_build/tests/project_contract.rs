// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::{BuildProject, HostOs, LocalBindings, settings::SettingsDocument};
use serde_json::{Value, json};

fn project_value() -> Value {
    json!({
        "schemaVersion": 1, "id": "application", "label": "Control application",
        "processors": [
            {"id":"cm7", "label":"Control", "architecture":"arm", "device":"catalog:board/core0"},
            {"id":"cm4", "label":"Acquisition", "architecture":"arm"},
            {"id":"host", "label":"Simulation", "architecture":"x86_64"}
        ],
        "images": [
            {"key":{"coreRole":"cm7","imageId":"app"}, "label":"Control firmware", "securityDomain":"nonsecure"},
            {"key":{"coreRole":"cm4","imageId":"app"}, "label":"Acquisition firmware"},
            {"key":{"coreRole":"host","imageId":"app"}, "label":"Simulator"}
        ],
        "configurations": [
            {"id":"factory-ram", "label":"Factory RAM (custom)", "units":[
                {"id":"control", "label":"Control", "sourceRoot":"CM7", "provider":{"id":"cmake", "schemaVersion":1, "settings":{"configurePreset":"Factory-RAM"}}, "dependsOn":["acquisition"]},
                {"id":"acquisition", "label":"Acquisition", "sourceRoot":"CM4", "provider":{"id":"cmake", "schemaVersion":1, "settings":{"configurePreset":"Acquisition"}}}
            ], "images":[
                {"image":{"coreRole":"cm7","imageId":"app"}, "unit":"control", "artifact":"control-firmware"},
                {"image":{"coreRole":"cm4","imageId":"app"}, "unit":"acquisition", "artifact":"acquisition-firmware"}
            ]},
            {"id":"simulation", "label":"Host simulation", "units":[
                {"id":"host", "label":"Simulator", "sourceRoot":"simulation", "provider":{"id":"cmake", "schemaVersion":1, "settings":{"configurePreset":"Simulation"}}}
            ], "images":[{"image":{"coreRole":"host","imageId":"app"}, "unit":"host", "artifact":"simulator"}]}
        ]
    })
}

fn project() -> Result<BuildProject> {
    Ok(serde_json::from_value(project_value())?)
}

#[test]
fn shared_compilers_respect_architecture_overrides_and_imported_recipes() -> Result<()> {
    let mut value = project_value();
    value["configurations"][0]["units"][0]["provider"]["id"] = "native-cmake".into();
    value["configurations"][0]["units"][0]["bkptImage"] = json!({"coreRole":"cm7","imageId":"app"});
    value["configurations"][1]["units"][0]["provider"]["id"] = "native-cmake".into();
    value["configurations"][1]["units"][0]["bkptImage"] = json!({"coreRole":"host","imageId":"app"});
    let project: BuildProject = serde_json::from_value(value)?;
    let local: LocalBindings = serde_json::from_value(json!({"schemaVersion":1,"projectId":"application","tools":{
        "shared/arm/compiler_c":"/tools/arm-gcc", "shared/arm/compiler_cxx":"/tools/arm-g++",
        "shared/x86_64/compiler_c":"/tools/host-gcc", "factory-ram/control/compiler_c":"/tools/custom-gcc"
    }}))?;
    let effective = bkpt_build::service::effective_tools(&project, &local);
    assert_eq!(effective.tools["factory-ram/control/compiler_c"], "/tools/custom-gcc");
    assert_eq!(effective.tools["factory-ram/control/compiler_cxx"], "/tools/arm-g++");
    assert_eq!(effective.tools["simulation/host/compiler_c"], "/tools/host-gcc");
    assert!(!effective.tools.contains_key("factory-ram/acquisition/compiler_c"));
    assert!(!local.tools.contains_key("simulation/host/compiler_c"));
    Ok(())
}

#[test]
fn dual_image_plan_preserves_roles_and_orders_dependencies() -> Result<()> {
    let project = project()?;
    let plan = project.plan("factory-ram")?;
    assert_eq!(plan.configuration.label, "Factory RAM (custom)");
    assert_eq!(
        plan.stages
            .iter()
            .flatten()
            .map(|unit| unit.id.as_str())
            .collect::<Vec<_>>(),
        ["acquisition", "control"]
    );
    assert_eq!(plan.configuration.images.len(), 2);
    assert_ne!(
        plan.configuration.images[0].image,
        plan.configuration.images[1].image
    );
    assert_eq!(project.plan("simulation")?.configuration.images.len(), 1);
    assert!(project.plan("Debug").is_err());
    Ok(())
}

#[test]
fn one_build_unit_can_produce_two_images_and_keep_mixed_architectures() -> Result<()> {
    let mut value = project_value();
    value["processors"][1]["architecture"] = json!("riscv");
    value["configurations"][0]["units"][0]["dependsOn"] = json!([]);
    value["configurations"][0]["units"]
        .as_array_mut()
        .expect("units")
        .truncate(1);
    value["configurations"][0]["images"][1]["unit"] = json!("control");
    let project: BuildProject = serde_json::from_value(value)?;
    let plan = project.plan("factory-ram")?;
    assert_eq!(plan.stages.len(), 1);
    assert_eq!(plan.stages[0].len(), 1);
    assert_eq!(plan.configuration.images.len(), 2);
    assert_eq!(project.processors[1].architecture, "riscv");
    Ok(())
}

#[test]
fn secure_and_nonsecure_images_can_share_a_processor() -> Result<()> {
    let mut value = project_value();
    value["images"][1]["key"] = json!({"coreRole":"cm7","imageId":"secure"});
    value["images"][1]["securityDomain"] = json!("secure");
    value["configurations"][0]["images"][1]["image"] = value["images"][1]["key"].clone();
    serde_json::from_value::<BuildProject>(value)?.validate()?;
    Ok(())
}

#[test]
fn cycles_and_missing_dependencies_block_planning() -> Result<()> {
    let mut project = project()?;
    project.configurations[0].units[1].depends_on = vec!["control".into()];
    assert!(
        project
            .plan("factory-ram")
            .expect_err("cycle")
            .to_string()
            .contains("cycle")
    );
    project.configurations[0].units[1].depends_on = vec!["absent".into()];
    assert!(
        project
            .validate()
            .expect_err("missing")
            .to_string()
            .contains("unknown dependency")
    );
    project.configurations[0].units[1].depends_on = vec!["acquisition".into()];
    assert!(project.validate().is_err());
    Ok(())
}

#[test]
fn malformed_identity_references_and_shared_paths_are_rejected() -> Result<()> {
    let cases = [
        ("/schemaVersion", json!(5)),
        ("/processors/1/id", json!("cm7")),
        ("/images/0/key/coreRole", json!("missing")),
        ("/images/0/key/imageId", json!("")),
        ("/configurations/1/id", json!("factory-ram")),
        ("/configurations/0/units/1/id", json!("control")),
        ("/configurations/0/images/0/unit", json!("missing")),
        ("/configurations/0/images/0/image/imageId", json!("missing")),
        (
            "/configurations/0/units/0/sourceRoot",
            json!("C:\\projects\\CM7"),
        ),
        ("/configurations/0/units/0/sourceRoot", json!("../CM7")),
        (
            "/configurations/0/units/0/sourceRoot",
            json!("/home/source"),
        ),
        ("/configurations/0/units/0/provider/schemaVersion", json!(0)),
    ];
    for (path, replacement) in cases {
        let mut value = project_value();
        *value.pointer_mut(path).expect("fixture pointer") = replacement;
        let project: BuildProject = serde_json::from_value(value)?;
        assert!(project.validate().is_err(), "accepted {path}");
    }
    Ok(())
}

#[test]
fn duplicate_image_bindings_do_not_collapse_silently() -> Result<()> {
    let mut project = project()?;
    let duplicate = project.configurations[0].images[0].clone();
    project.configurations[0].images.push(duplicate);
    assert!(project.validate().is_err());
    Ok(())
}

#[test]
fn parallel_stage_order_is_deterministic_without_claiming_safe_concurrency() -> Result<()> {
    let mut project = project()?;
    project.configurations[0].units[0].depends_on.clear();
    let plan = project.plan("factory-ram")?;
    assert_eq!(plan.stages.len(), 1);
    assert_eq!(
        plan.stages[0]
            .iter()
            .map(|unit| unit.id.as_str())
            .collect::<Vec<_>>(),
        ["control", "acquisition"]
    );
    Ok(())
}

#[test]
fn updating_build_intent_preserves_debugger_legacy_and_unknown_fields() -> Result<()> {
    let mut value = project_value();
    value["extension"] = json!({"futureHint":[1,2,3]});
    value["processors"][0]["boardHint"] = json!("board-a");
    value["configurations"][0]["units"][0]["provider"]["extraHint"] = json!(true);
    let original = json!({"debug":{"session":{"schemaVersion":1,"keep":true}}, "build":{"customEnabled":true,"customScript":"legacy.sh","project":value}, "other":{"unchanged":[1,2]}});
    let bytes = serde_json::to_vec(&original)?;
    let document = SettingsDocument::from_bytes(&bytes)?;
    let mut project = document.project()?.expect("project");
    project.label = "Renamed project".into();
    let updated: Value = serde_json::from_slice(&document.with_build(&project, &native_paths(), None)?)?;
    assert_eq!(updated["debug"], original["debug"]);
    assert_eq!(updated["other"], original["other"]);
    assert_eq!(updated["build"]["customScript"], "legacy.sh");
    assert_eq!(
        updated["build"]["project"]["extension"],
        original["build"]["project"]["extension"]
    );
    assert_eq!(
        updated["build"]["project"]["processors"][0]["boardHint"],
        "board-a"
    );
    assert_eq!(
        updated["build"]["project"]["configurations"][0]["units"][0]["provider"]["extraHint"],
        true
    );
    assert_eq!(bytes, serde_json::to_vec(&original)?);
    Ok(())
}

#[test]
fn future_settings_cannot_be_silently_downgraded() -> Result<()> {
    let mut value = project_value();
    value["schemaVersion"] = json!(99);
    let document = SettingsDocument::from_bytes(&serde_json::to_vec(&json!({"build":{"project":value}}))?,
    )?;
    assert!(document.project().is_err());
    assert!(document.with_build(&project()?, &native_paths(), None).is_err());
    Ok(())
}

#[test]
fn legacy_build_is_preserved_without_inventing_a_native_project() -> Result<()> {
    let document = SettingsDocument::from_bytes(br#"{"build":{"customEnabled":true,"customScript":"build.sh"}}"#,
    )?;
    assert!(document.project()?.is_none());
    assert!(SettingsDocument::from_bytes(br#"{"build":false}"#).is_err());
    assert!(SettingsDocument::from_bytes(&vec![b' '; 1024 * 1024 + 1]).is_err());
    Ok(())
}

fn native_paths() -> LocalBindings {
    local(if cfg!(windows) { "C:/Tools/cmake.exe" } else { "/opt/cmake" })
}

fn local(path: &str) -> LocalBindings {
    LocalBindings {
        include_roots: Default::default(),
        schema_version: 1,
        project_id: "application".into(),
        tools: [("cmake".into(), path.into())].into(),
        build_directories: Default::default(),
        extra: Default::default(),
    }
}

#[test]
fn paths_validate_for_the_running_os_without_serializing_machine_identity() -> Result<()> {
    let project = project()?;
    for (os, path) in [
        (HostOs::Win, "C:\\Tools with spaces\\cmake.exe"),
        (HostOs::Linux, "/opt/tools/cmake"),
        (HostOs::Mac, "/Applications/Tools/cmake"),
    ] {
        let bindings = local(path);
        bindings.validate_paths_for(&project, os)?;
        let value = serde_json::to_value(&bindings)?;
        assert_eq!(value["tools"]["cmake"], path);
        assert!(value.get("os").is_none() && value.get("hostId").is_none());
    }
    let original = SettingsDocument::from_bytes(br#"{"debug":{"sessionLocal":{"keep":true}}}"#)?;
    let bytes = original.with_build(&project, &native_paths(), None)?;
    let updated: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(updated["debug"]["sessionLocal"]["keep"], true);
    assert_eq!(updated["build"]["project"]["id"], "application");
    assert_eq!(updated["build"]["local"], serde_json::to_value(native_paths())?);
    assert!(
        local("C:relative")
            .validate_paths_for(&project, HostOs::Win)
            .is_err()
    );
    assert!(
        local("\\\\wsl$\\Linux\\cmake")
            .validate_paths_for(&project, HostOs::Win)
            .is_err()
    );
    assert!(
        local("cmake")
            .validate_paths_for(&project, HostOs::Linux)
            .is_err()
    );
    assert!(
        local("C:/Tools/cmake")
            .validate_paths_for(&project, HostOs::Mac)
            .is_err()
    );
    Ok(())
}

#[test]
fn stale_local_unit_bindings_and_future_local_versions_need_reconciliation() -> Result<()> {
    let project = project()?;
    let mut bindings = local("/opt/cmake");
    bindings.build_directories.insert(
        "factory-ram".into(),
        [("control".into(), "/build/control".into())].into(),
    );
    bindings.validate_paths_for(&project, HostOs::Linux)?;
    bindings
        .build_directories
        .get_mut("factory-ram")
        .expect("configuration")
        .insert("deleted".into(), "/build/deleted".into());
    assert!(
        bindings
            .validate_paths_for(&project, HostOs::Linux)
            .is_err()
    );
    bindings.build_directories.clear();
    bindings.schema_version = 99;
    let document = SettingsDocument::from_bytes(
        &serde_json::to_vec(&json!({"build":{"project":project,"local":bindings}}))?,
    )?;
    assert!(document.with_build(&project, &native_paths(), None).is_err());
    Ok(())
}

#[test]
fn project_and_paths_must_agree_before_either_is_written() -> Result<()> {
    let document = SettingsDocument::from_bytes(b"{}")?;
    let mut paths = native_paths();
    paths.project_id = "other".into();
    assert!(document.with_build(&project()?, &paths, None).is_err());
    assert!(document.resolve()?.project.is_none());
    Ok(())
}

#[test]
fn future_schema_is_reported_before_changed_shape_decoding_and_never_merged() -> Result<()> {
    let future = SettingsDocument::from_bytes(br#"{"build":{"project":{"schemaVersion":5,"processors":false}}}"#,
    )?;
    let message = future.resolve()
        .expect_err("future version")
        .to_string();
    assert!(
        message.contains("Unsupported build project schema version 5"),
        "{message}"
    );
    Ok(())
}

#[test]
fn orphan_paths_are_flagged_and_require_review_before_replacement() -> Result<()> {
    let paths = serde_json::to_value(native_paths())?;
    let document = SettingsDocument::from_bytes(&serde_json::to_vec(&json!({"build":{"local":paths}}))?)?;
    assert!(document.resolve()?.local.valid().is_none());
    assert!(document.with_build(&project()?, &native_paths(), None).is_err());
    assert!(document.with_build(&project()?, &native_paths(), Some(&paths)).is_ok());
    Ok(())
}

#[test]
fn image_selection_builds_only_the_required_unit_closure() -> Result<()> {
    let project = project()?;
    let acquisition = project.images[1].key.clone();
    let plan = project.plan_images("factory-ram", &[acquisition])?;
    assert_eq!(plan.stages.len(), 1);
    assert_eq!(plan.stages[0][0].id, "acquisition");
    assert_eq!(plan.images.len(), 1);
    let control = project.images[0].key.clone();
    assert_eq!(
        project.plan_images("factory-ram", &[control])?.stages.len(),
        2
    );
    assert!(
        project
            .plan_images("factory-ram", &[project.images[2].key.clone()])
            .is_err()
    );
    assert!(project.plan_images("factory-ram", &[]).is_err());
    Ok(())
}

#[test]
fn two_images_cannot_accidentally_select_the_same_artifact() -> Result<()> {
    let mut project = project()?;
    project.configurations[0].images[1].unit = "control".into();
    project.configurations[0].images[1].artifact = "control-firmware".into();
    assert!(project.validate().is_err());
    Ok(())
}

#[test]
fn obsolete_local_ids_do_not_prevent_project_loading() -> Result<()> {
    let mut paths = native_paths();
    paths.build_directories.insert("deleted".into(), Default::default());
    let bytes = serde_json::to_vec(&json!({"build":{"project":project()?, "local":paths}}))?;
    let loaded = SettingsDocument::from_bytes(&bytes)?.resolve()?;
    assert_eq!(loaded.project, Some(project()?));
    assert!(matches!(loaded.local, bkpt_build::settings::LocalResolution::NeedsReconciliation { .. }));
    Ok(())
}

#[test]
fn copied_project_paths_require_review_only_if_inconsistent() -> Result<()> {
    let project = project()?;
    let mut paths = native_paths();
    paths.project_id = "different-project".into();
    let old = serde_json::to_value(paths)?;
    let bytes = serde_json::to_vec(&json!({"build":{"project":project,"local":old}}))?;
    let loaded = SettingsDocument::from_bytes(&bytes)?;
    assert!(loaded.with_build(&project, &native_paths(), None).is_err());
    assert!(loaded.with_build(&project, &native_paths(), Some(&json!({}))).is_err());
    let repaired = loaded.with_build(&project, &native_paths(), Some(&old))?;
    assert_eq!(SettingsDocument::from_bytes(&repaired)?.resolve()?.local.valid(), Some(&native_paths()));
    Ok(())
}

#[test]
fn unreadable_local_blocks_require_exact_reviewed_replacement() -> Result<()> {
    let wrong_os = local(if cfg!(windows) { "/opt/cmake" } else { "C:/Tools/cmake.exe" });
    for old in [
        json!({"schemaVersion":99,"futureShape":["retained"]}),
        json!({"schemaVersion":1,"tools":false}),
        serde_json::to_value(wrong_os)?,
    ] {
        let original = json!({"build":{"project":project()?,"local":old,"customEnabled":true},"debugger":{"keep":true}});
        let document = SettingsDocument::from_bytes(&serde_json::to_vec(&original)?)?;
        let resolved = document.resolve()?;
        assert!(resolved.project.is_some());
        let bkpt_build::settings::LocalResolution::NeedsReconciliation { raw: Some(reviewed), reason } = resolved.local
        else { panic!("expected inspectable recovery state") };
        assert_eq!(reviewed, old);
        assert!(!reason.is_empty());
        let replacement = native_paths();
        assert!(document.with_build(&project()?, &replacement, None).is_err());
        assert!(document.with_build(&project()?, &replacement, Some(&json!({"wrong":"record"}))).is_err());
        let bytes = document.with_build(&project()?, &replacement, Some(&reviewed))?;
        let saved: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(saved["debugger"], original["debugger"]);
        assert_eq!(saved["build"]["customEnabled"], original["build"]["customEnabled"]);
        assert_eq!(SettingsDocument::from_bytes(&bytes)?.resolve()?.local.valid(), Some(&replacement));
    }
    Ok(())
}
