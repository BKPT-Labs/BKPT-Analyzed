// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::Result;
use bkpt_build::{
    BuildProject, ImageKey, LocalBindings,
    includes::{self, Directory, Group},
};
use serde_json::json;
use std::{collections::BTreeMap, fs};

fn project() -> Result<BuildProject> {
    let key = ImageKey {
        core_role: "user-core".into(),
        image_id: "application".into(),
    };
    let group = includes::group_id(&key);
    let mut project: BuildProject = serde_json::from_value(json!({
        "schemaVersion":4,"id":"includes","label":"User project",
        "processors":[{"id":"user-core","label":"Control processor","architecture":"arm"}],
        "images":[{"key":key,"label":"Flight controller"}],
        "configurations":(["debug","release"].map(|configuration| json!({
            "id":configuration,"label":configuration,
            "units":[{"id":"firmware","label":"Flight controller","sourceRoot":".","provider":{"id":"native-cmake","schemaVersion":3,"settings":{"targets":[{"name":"app","kind":"executable","sources":{"folders":["."]},"includeGroup":group}]}}}],
            "images":[{"image":key,"unit":"firmware","artifact":"app"}]
        })))
    }))?;
    project.include_settings.groups.insert(
        group,
        Group {
            source_root: ".".into(),
            directories: vec!["include".into()],
        },
    );
    Ok(project)
}

#[test]
fn shared_configuration_lists_survive_renames_and_preserve_explicit_overrides() -> Result<()> {
    let mut project = project()?;
    project.validate()?;
    includes::set_directories(
        &mut project,
        "debug",
        "firmware",
        "app",
        vec!["common".into(), "include".into()],
    )?;
    project.processors[0].label = "Simulation and control".into();
    project.images[0].label = "Renamed firmware".into();
    assert_eq!(
        includes::settings(&project, "release", "firmware")?.targets[0].include_directories,
        vec![Directory::from("common"), Directory::from("include")]
    );
    let provider = &mut project.configurations[1].units[0].provider;
    provider.settings["targets"][0]["includeGroup"] = serde_json::Value::Null;
    provider.settings["targets"][0]["includeDirectories"] = json!(["release-only"]);
    includes::set_directories(
        &mut project,
        "debug",
        "firmware",
        "app",
        vec!["debug-and-inheritors".into()],
    )?;
    assert_eq!(
        includes::settings(&project, "release", "firmware")?.targets[0].include_directories,
        vec![Directory::from("release-only")]
    );
    project.validate()?;
    let bootloader = ImageKey {
        core_role: "user-core".into(),
        image_id: "bootloader".into(),
    };
    assert_ne!(
        includes::group_id(&bootloader),
        includes::group_id(&project.images[0].key)
    );
    Ok(())
}

#[test]
fn external_paths_remain_local_and_order_and_kind_reach_cmake() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("project");
    let sdk = temporary.path().join("SDK with spaces");
    fs::create_dir_all(root.join("include"))?;
    fs::create_dir_all(&sdk)?;
    fs::write(
        root.join("main.c"),
        "// SPDX-License-Identifier: GPL-3.0-or-later\nint main(void) { return 0; }",
    )?;
    let mut project = project()?;
    project
        .include_settings
        .roots
        .insert("sdk".into(), "Company SDK".into());
    includes::set_directories(
        &mut project,
        "debug",
        "firmware",
        "app",
        vec![
            "include".into(),
            Directory::Qualified {
                root: Some("sdk".into()),
                path: ".".into(),
                system: true,
            },
        ],
    )?;
    let local: LocalBindings = serde_json::from_value(
        json!({"schemaVersion":1,"projectId":"includes","includeRoots":{"sdk":{"path":sdk}}}),
    )?;
    local.validate_for(&project)?;
    let portable = serde_json::to_string(&project)?;
    assert!(!portable.contains("SDK with spaces"));
    let mut settings = includes::settings(&project, "debug", "firmware")?;
    assert!(settings.prepare(&root, &root.join("build"), &[]).is_err());
    includes::bind(&mut settings, &project, &local)?;
    let prepared = settings.prepare(&root, &root.join("build"), &[])?;
    let recipe = prepared
        .files
        .values()
        .find(|text| text.contains("target_include_directories"))
        .expect("recipe");
    assert!(recipe.contains("SYSTEM PRIVATE"));
    assert!(
        recipe.find("include").expect("local include")
            < recipe.find("SDK with spaces").expect("external include")
    );
    assert!(!sdk.join(".bkpt").exists());
    assert_eq!(
        Directory::from(".").resolve(&root, &BTreeMap::new())?,
        root.canonicalize()?
    );
    assert!(
        Directory::from("../SDK with spaces")
            .resolve(&root, &BTreeMap::new())
            .is_err()
    );
    Ok(())
}

#[test]
fn stale_binding_does_not_poison_other_host_tools() -> Result<()> {
    let project = project()?;
    let local: LocalBindings = serde_json::from_value(
        json!({"schemaVersion":1,"projectId":"includes","includeRoots":{"removed-sdk":{"path":"C:/stale/path"}}}),
    )?;
    local.validate_for(&project)?;
    Ok(())
}

#[test]
fn legacy_relative_lists_and_version_guards_are_preserved() -> Result<()> {
    let mut project = project()?;
    let provider = &mut project.configurations[0].units[0].provider;
    provider.schema_version = 1;
    provider.settings["targets"][0]
        .as_object_mut()
        .expect("target")
        .remove("includeGroup");
    provider.settings["targets"][0]["includeDirectories"] = json!(["legacy/include"]);
    assert_eq!(
        includes::settings(&project, "debug", "firmware")?.targets[0].include_directories,
        vec![Directory::from("legacy/include")]
    );
    project.schema_version = 3;
    assert!(project.validate().is_err());
    Ok(())
}

#[test]
fn compiler_dependency_paths_preserve_spaces_apostrophes_and_make_escapes() -> Result<()> {
    assert_eq!(
        includes::parse_depfile(
            "CMakeFiles/app.dir/main.o: C:/project/main.c \\\r\n C:/SDK/first's\\ header.h C:/SDK/hash\\#name.h C:/SDK/$$cash.h\n"
        )?,
        [
            "C:/project/main.c",
            "C:/SDK/first's header.h",
            "C:/SDK/hash#name.h",
            "C:/SDK/$cash.h"
        ]
    );
    assert_eq!(
        includes::parse_depfile(
            "object\\: name.o: /sdk/header\\ with\\ spaces.h /sdk/colon\\:name.h\n/sdk/header\\ with\\ spaces.h:\n"
        )?,
        ["/sdk/header with spaces.h", "/sdk/colon:name.h"]
    );
    assert!(includes::parse_depfile("broken rule").is_err());
    assert!(serde_json::from_value::<Directory>(json!({"path":"include","sytem":true})).is_err());
    Ok(())
}
